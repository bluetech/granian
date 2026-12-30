import gc
import socket

import pytest

from granian._granian import SocketHolder


def test_socket_holder_clones_python_socket():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        address = sock.getsockname()
        holder = SocketHolder(sock, 0)

    with holder.get_socket() as clone:
        assert clone.getsockname() == address
        assert clone.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN)


def test_socket_holder_reconstruction_does_not_alias():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        first = SocketHolder(sock, 0)

    transferred = first.get_socket()
    second = SocketHolder(transferred, 0)
    transferred.close()

    first_socket = first.get_socket()
    second_socket = second.get_socket()
    assert first_socket.fileno() != second_socket.fileno()
    first_socket.close()
    del first
    gc.collect()

    with second.get_socket() as clone:
        assert clone.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN)
    second_socket.close()


def test_socket_holder_rejects_raw_and_closed_descriptors():
    with pytest.raises(TypeError, match='socket.socket'):
        SocketHolder(3, 0)

    sock = socket.socket()
    sock.close()
    with pytest.raises(ValueError, match='closed'):
        SocketHolder(sock, 0)
