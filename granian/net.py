import copyreg
import sys

from ._granian import ListenerSpec as SocketSpec


copyreg.pickle(SocketSpec, lambda v: (SocketSpec, v.__getstate__()))

if sys.platform != 'win32':
    from ._granian import UnixListenerSpec as UnixSocketSpec

    copyreg.pickle(UnixSocketSpec, lambda v: (UnixSocketSpec, v.__getstate__()))
else:
    UnixSocketSpec = None
