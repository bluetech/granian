import gc
import io
import os
import socket

import pytest

from granian._granian import IPCReceiverHandle, IPCSenderHandle, SocketHolder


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


def test_ipc_handles_clone_owned_file_objects():
    receiver_fd, sender_fd = os.pipe()
    with io.FileIO(receiver_fd, 'rb', closefd=True) as receiver:
        receiver_handle = IPCReceiverHandle(0, receiver)
    with io.FileIO(sender_fd, 'wb', closefd=True) as sender:
        sender_handle = IPCSenderHandle(sender)

    assert receiver_handle is not None
    assert sender_handle is not None

    with pytest.raises(TypeError, match='io.FileIO'):
        IPCReceiverHandle(0, receiver_fd)
    with pytest.raises(TypeError, match='io.FileIO'):
        IPCSenderHandle(sender_fd)
