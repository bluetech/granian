import os
import socket
import sys
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from ._granian import SocketHolder
from .errors import ConfigurationError
from .log import logger


_ENVIRONMENT_KEYS = ('LISTEN_PID', 'LISTEN_FDS', 'LISTEN_FDNAMES')
_LISTEN_FDS_START = 3


@dataclass(frozen=True)
class ActivatedSocket:
    holder: SocketHolder
    family: socket.AddressFamily
    address: Any
    name: str | None

    @property
    def is_uds(self) -> bool:
        return self.family == socket.AF_UNIX

    @property
    def display_address(self) -> str:
        if self.is_uds:
            address = os.fsdecode(self.address)
            if address.startswith('\0'):
                address = f'@{address[1:]}'
            return f'unix:{address}'

        host, port = self.address[:2]
        if self.family == socket.AF_INET6:
            host = f'[{host}]'
        return f'{host}:{port}'


def _activation_error(message: str):
    logger.error(f'Systemd socket activation failed: {message}')
    raise ConfigurationError('systemd')


def _parse_pid(value: str) -> int:
    try:
        pid = int(value)
    except ValueError:
        _activation_error('LISTEN_PID is not a valid process ID')
    if pid <= 0:
        _activation_error('LISTEN_PID is not a valid process ID')
    return pid


def _parse_fds(value: str | None) -> int:
    if value is None:
        _activation_error('LISTEN_FDS is missing')
    try:
        count = int(value)
    except ValueError:
        _activation_error('LISTEN_FDS is not a valid descriptor count')
    if count != 1:
        _activation_error(f'exactly one listening socket is required, got {count}')
    return count


def _parse_fd_names(value: str | None) -> tuple[str | None, ...]:
    if value is None:
        return (None,)

    names = tuple(name or None for name in value.split(':'))
    if len(names) != 1:
        _activation_error(f'LISTEN_FDNAMES does not match LISTEN_FDS: {value!r}')
    return names


def _validate_socket(sock: socket.socket) -> tuple[socket.AddressFamily, Any]:
    try:
        if sock.family not in {socket.AF_INET, socket.AF_INET6, socket.AF_UNIX}:
            _activation_error('the activated descriptor is not an IP or Unix socket')
        if sock.getsockopt(socket.SOL_SOCKET, socket.SO_TYPE) != socket.SOCK_STREAM:
            _activation_error('the activated descriptor is not a stream socket')
        if not sock.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN):
            _activation_error('the activated descriptor is not a listening socket')
        return sock.family, sock.getsockname()
    except OSError as exc:
        _activation_error(f'the activated descriptor is invalid: {exc.strerror or exc}')


def _clear_environment():
    for key in _ENVIRONMENT_KEYS:
        os.environ.pop(key, None)


def get_systemd_socket(environ: Mapping[str, str] | None = None) -> ActivatedSocket | None:
    environ = os.environ if environ is None else environ
    listen_pid = environ.get('LISTEN_PID')
    if listen_pid is None:
        return None

    pid = _parse_pid(listen_pid)
    if pid != os.getpid():
        return None

    try:
        if sys.platform == 'win32':
            _activation_error('systemd is not available on Windows')

        _parse_fds(environ.get('LISTEN_FDS'))
        name = _parse_fd_names(environ.get('LISTEN_FDNAMES'))[0]
        try:
            with socket.socket(fileno=_LISTEN_FDS_START) as sock:
                family, address = _validate_socket(sock)
                holder = SocketHolder(sock, 0)
        except OSError as exc:
            _activation_error(f'file descriptor {_LISTEN_FDS_START} is unavailable: {exc.strerror or exc}')
        return ActivatedSocket(holder, family, address, name)
    finally:
        if environ is os.environ:
            _clear_environment()
