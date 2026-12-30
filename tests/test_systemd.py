import asyncio
import multiprocessing as mp
import os
import queue
import socket
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

import pytest
from punkreq import asyncio as punkreq

from granian import Granian
from granian._systemd import _validate_socket
from granian.errors import ConfigurationError


IS_WIN = sys.platform == 'win32'


def _serve_activated(listener, ready, interface, **kwargs):
    if listener.fileno() == 3:
        listener.detach()
    else:
        os.dup2(listener.fileno(), 3, inheritable=True)

    os.environ['LISTEN_PID'] = str(os.getpid())
    os.environ['LISTEN_FDS'] = '1'
    os.environ['LISTEN_FDNAMES'] = 'granian-test'

    server = Granian(f'tests.apps.{interface}:app', interface=interface, **kwargs)

    @server.on_startup
    def on_startup():
        assert not any(key in os.environ for key in ('LISTEN_PID', 'LISTEN_FDS', 'LISTEN_FDNAMES'))
        ready.put(True)

    server.serve()


@contextmanager
def _activated_server(listener, interface, **kwargs):
    ctx = mp.get_context('spawn')
    ready = ctx.Queue()
    proc = ctx.Process(target=_serve_activated, args=(listener, ready, interface), kwargs=kwargs)
    proc.start()

    try:
        deadline = asyncio.get_event_loop().time() + 5
        while True:
            try:
                ready.get(timeout=0.1)
                break
            except queue.Empty:
                if not proc.is_alive():
                    raise RuntimeError(f'Systemd-activated server exited with code {proc.exitcode}')
                if asyncio.get_event_loop().time() >= deadline:
                    raise RuntimeError('Systemd-activated server did not start')
        yield proc
    finally:
        ready.close()
        if proc.is_alive():
            proc.terminate()
        proc.join(timeout=2)
        if proc.is_alive():
            proc.kill()
            proc.join()


@pytest.mark.asyncio
@pytest.mark.skipif(IS_WIN, reason='systemd is not available on Windows')
@pytest.mark.skipif(bool(os.getenv('PGO_RUN')), reason='PGO build')
@pytest.mark.parametrize(
    ('interface', 'runtime_mode'),
    (
        ('asgi', 'mt'),
        ('asgi', 'st'),
        ('rsgi', 'st'),
        ('wsgi', 'st'),
    ),
)
async def test_systemd_tcp_activation(interface, runtime_mode):
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        port = listener.getsockname()[1]
        with _activated_server(
            listener,
            interface,
            address='127.0.0.2',
            port=1,
            workers=2,
            runtime_threads=2,
            runtime_mode=runtime_mode,
            loop='asyncio',
            websockets=False,
        ) as proc:
            res = await punkreq.get(f'http://127.0.0.1:{port}/info?test=true')
            await res.read()
            assert proc.is_alive()

    assert res.status_code == 200
    assert res.headers['content-type'] == 'application/json'


@pytest.mark.asyncio
@pytest.mark.skipif(IS_WIN, reason='systemd is not available on Windows')
@pytest.mark.skipif(bool(os.getenv('PGO_RUN')), reason='PGO build')
async def test_systemd_tls_activation():
    certs_path = Path.cwd() / 'tests' / 'fixtures' / 'tls'

    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        port = listener.getsockname()[1]
        with _activated_server(
            listener,
            'asgi',
            runtime_mode='st',
            loop='asyncio',
            ssl_cert=certs_path / 'cert.pem',
            ssl_key=certs_path / 'key.pem',
            websockets=False,
        ):
            res = await punkreq.get(f'https://127.0.0.1:{port}/info?test=true', verify=False)
            await res.read()

    assert res.status_code == 200


@pytest.mark.asyncio
@pytest.mark.skipif(IS_WIN, reason='systemd is not available on Windows')
@pytest.mark.skipif(bool(os.getenv('PGO_RUN')), reason='PGO build')
async def test_systemd_uds_activation_preserves_socket():
    socket_path = Path(tempfile.gettempdir()) / f'granian-systemd-{os.getpid()}.sock'
    socket_path.unlink(missing_ok=True)
    try:
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(socket_path))
            listener.listen()
            with _activated_server(
                listener,
                'asgi',
                runtime_mode='st',
                runtime_threads=2,
                loop='asyncio',
                websockets=False,
            ):
                reader, writer = await asyncio.open_unix_connection(str(socket_path))
                writer.write(b'GET /info HTTP/1.1\r\nHost: granian\r\nConnection: close\r\n\r\n')
                await writer.drain()
                response = await reader.read()
                writer.close()
                await writer.wait_closed()

        assert b'200 OK' in response
        assert socket_path.exists()
    finally:
        socket_path.unlink(missing_ok=True)


@pytest.mark.skipif(IS_WIN, reason='systemd is not available on Windows')
@pytest.mark.parametrize(
    'env',
    (
        {'LISTEN_PID': 'invalid', 'LISTEN_FDS': '1'},
        {'LISTEN_PID': '{pid}'},
        {'LISTEN_PID': '{pid}', 'LISTEN_FDS': '0'},
        {'LISTEN_PID': '{pid}', 'LISTEN_FDS': '2'},
        {'LISTEN_PID': '{pid}', 'LISTEN_FDS': 'invalid'},
        {'LISTEN_PID': '{pid}', 'LISTEN_FDS': '1', 'LISTEN_FDNAMES': 'one:two'},
    ),
)
def test_systemd_invalid_environment(monkeypatch, env):
    from granian._systemd import get_systemd_socket

    for key, value in env.items():
        monkeypatch.setenv(key, value.format(pid=os.getpid()))

    with pytest.raises(ConfigurationError, match='systemd'):
        get_systemd_socket()

    if env['LISTEN_PID'] != 'invalid':
        assert not any(key in os.environ for key in ('LISTEN_PID', 'LISTEN_FDS', 'LISTEN_FDNAMES'))


@pytest.mark.skipif(IS_WIN, reason='systemd is not available on Windows')
def test_systemd_foreign_pid_is_ignored(monkeypatch):
    from granian._systemd import get_systemd_socket

    monkeypatch.setenv('LISTEN_PID', str(os.getpid() + 1))
    monkeypatch.setenv('LISTEN_FDS', 'invalid')

    assert get_systemd_socket() is None
    assert os.environ['LISTEN_FDS'] == 'invalid'


@pytest.mark.skipif(IS_WIN, reason='systemd is not available on Windows')
def test_systemd_rejects_non_listening_sockets():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as datagram:
        with pytest.raises(ConfigurationError, match='systemd'):
            _validate_socket(datagram)

    with socket.socket() as stream:
        with pytest.raises(ConfigurationError, match='systemd'):
            _validate_socket(stream)

    read_fd, write_fd = os.pipe()
    try:
        with pytest.raises(OSError):
            socket.socket(fileno=os.dup(read_fd))
    finally:
        os.close(read_fd)
        os.close(write_fd)
