use anyhow::Result;
use pyo3::{IntoPyObjectExt, prelude::*};

use std::net::{IpAddr, TcpListener};
#[cfg(unix)]
use std::os::unix::{
    io::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
    net::UnixListener,
};
#[cfg(windows)]
use std::os::windows::io::{AsRawSocket, BorrowedSocket, FromRawSocket, IntoRawSocket, OwnedSocket};

use socket2::{Domain, Protocol, Socket, Type};

struct PythonSocket {
    socket: Socket,
    uds: bool,
    listening: bool,
}

#[cfg(unix)]
fn socket_from_py(sock: &Bound<PyAny>) -> PyResult<PythonSocket> {
    let socket_module = PyModule::import(sock.py(), "socket")?;
    let socket_type = socket_module.getattr("socket")?;
    if !sock.is_exact_instance(&socket_type) {
        return Err(pyo3::exceptions::PyTypeError::new_err(
            "expected a socket.socket instance",
        ));
    }

    let fd = sock.call_method0("fileno")?.extract::<i64>()?;
    let fd = i32::try_from(fd).map_err(|_| pyo3::exceptions::PyValueError::new_err("invalid socket descriptor"))?;
    if fd < 0 {
        return Err(pyo3::exceptions::PyValueError::new_err("socket is closed"));
    }

    let family = sock.getattr("family")?.extract::<i32>()?;
    let inet = socket_module.getattr("AF_INET")?.extract::<i32>()?;
    let inet6 = socket_module.getattr("AF_INET6")?.extract::<i32>()?;
    let unix = socket_module.getattr("AF_UNIX")?.extract::<i32>()?;
    if family != inet && family != inet6 && family != unix {
        return Err(pyo3::exceptions::PyValueError::new_err("expected an IP or Unix socket"));
    }

    let sol_socket = socket_module.getattr("SOL_SOCKET")?;
    let stream = socket_module.getattr("SOCK_STREAM")?.extract::<i32>()?;
    let so_type = socket_module.getattr("SO_TYPE")?;
    if sock
        .call_method1("getsockopt", (sol_socket.clone(), so_type))?
        .extract::<i32>()?
        != stream
    {
        return Err(pyo3::exceptions::PyValueError::new_err("expected a stream socket"));
    }
    let so_acceptconn = socket_module.getattr("SO_ACCEPTCONN")?;
    let listening = sock
        .call_method1("getsockopt", (sol_socket, so_acceptconn))?
        .extract::<i32>()?
        != 0;

    // SAFETY: `sock` is an exact, live Python socket object. The GIL remains held
    // while the descriptor is borrowed and cloned into a distinct owned handle.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    Ok(PythonSocket {
        socket: Socket::from(borrowed.try_clone_to_owned()?),
        uds: family == unix,
        listening,
    })
}

#[cfg(unix)]
fn socket_to_py(py: Python, socket: Socket) -> PyResult<Py<PyAny>> {
    let socket_type = PyModule::import(py, "socket")?.getattr("socket")?;
    let fd = socket.as_raw_fd();
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("fileno", fd)?;
    let fd = socket.into_raw_fd();
    let result = socket_type.call((), Some(&kwargs));
    match result {
        Ok(sock) => Ok(sock.unbind()),
        Err(err) => {
            // SAFETY: `socket` transferred its ownership to `fd`, and Python did
            // not accept it, so ownership must be reclaimed here.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
            Err(err)
        }
    }
}

#[cfg(windows)]
fn socket_from_py(sock: &Bound<PyAny>) -> PyResult<PythonSocket> {
    let socket_module = PyModule::import(sock.py(), "socket")?;
    let socket_type = socket_module.getattr("socket")?;
    if !sock.is_exact_instance(&socket_type) {
        return Err(pyo3::exceptions::PyTypeError::new_err(
            "expected a socket.socket instance",
        ));
    }

    let fd = sock.call_method0("fileno")?.extract::<i64>()?;
    if fd < 0 {
        return Err(pyo3::exceptions::PyValueError::new_err("socket is closed"));
    }

    let family = sock.getattr("family")?.extract::<i32>()?;
    let inet = socket_module.getattr("AF_INET")?.extract::<i32>()?;
    let inet6 = socket_module.getattr("AF_INET6")?.extract::<i32>()?;
    if family != inet && family != inet6 {
        return Err(pyo3::exceptions::PyValueError::new_err("expected an IP socket"));
    }

    let sol_socket = socket_module.getattr("SOL_SOCKET")?;
    let stream = socket_module.getattr("SOCK_STREAM")?.extract::<i32>()?;
    let so_type = socket_module.getattr("SO_TYPE")?;
    if sock
        .call_method1("getsockopt", (sol_socket.clone(), so_type))?
        .extract::<i32>()?
        != stream
    {
        return Err(pyo3::exceptions::PyValueError::new_err("expected a stream socket"));
    }
    let so_acceptconn = socket_module.getattr("SO_ACCEPTCONN")?;
    let listening = sock
        .call_method1("getsockopt", (sol_socket, so_acceptconn))?
        .extract::<i32>()?
        != 0;

    // SAFETY: `sock` is an exact, live Python socket object. The GIL remains held
    // while the socket is borrowed and cloned into a distinct owned handle.
    let borrowed = unsafe { BorrowedSocket::borrow_raw(fd as u64) };
    Ok(PythonSocket {
        socket: Socket::from(borrowed.try_clone_to_owned()?),
        uds: false,
        listening,
    })
}

#[cfg(windows)]
fn socket_to_py(py: Python, socket: Socket) -> PyResult<Py<PyAny>> {
    let socket_type = PyModule::import(py, "socket")?.getattr("socket")?;
    let fd = socket.as_raw_socket();
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("fileno", fd)?;
    let fd = socket.into_raw_socket();
    let result = socket_type.call((), Some(&kwargs));
    match result {
        Ok(sock) => Ok(sock.unbind()),
        Err(err) => {
            // SAFETY: `socket` transferred its ownership to `fd`, and Python did
            // not accept it, so ownership must be reclaimed here.
            drop(unsafe { OwnedSocket::from_raw_socket(fd) });
            Err(err)
        }
    }
}

#[derive(Clone)]
pub(crate) enum SockAddr {
    #[allow(clippy::upper_case_acronyms)]
    TCP(std::net::SocketAddr),
    #[cfg(unix)]
    #[allow(clippy::upper_case_acronyms)]
    UDS(tokio::net::unix::SocketAddr),
}

impl SockAddr {
    pub fn ip(&self) -> String {
        match self {
            Self::TCP(addr) => addr.ip().to_string(),
            #[cfg(unix)]
            Self::UDS(addr) => addr.as_pathname().map_or("", |v| v.to_str().unwrap()).to_string(),
        }
    }

    pub fn port(&self) -> u16 {
        match self {
            Self::TCP(addr) => addr.port(),
            #[cfg(unix)]
            Self::UDS(_) => 0,
        }
    }

    #[allow(clippy::inherent_to_string)]
    pub fn to_string(&self) -> String {
        match self {
            Self::TCP(addr) => addr.to_string(),
            #[cfg(unix)]
            Self::UDS(addr) => addr.as_pathname().map_or("", |v| v.to_str().unwrap()).to_string(),
        }
    }
}

#[pyclass(frozen, from_py_object, module = "granian._granian")]
#[derive(Clone)]
pub struct ListenerSpec {
    inp: (String, u16, i32),
    address: std::net::SocketAddr,
    domain: Domain,
    backlog: i32,
    resolved_port: std::sync::OnceLock<u16>,
}

#[cfg(unix)]
#[pyclass(frozen, from_py_object, module = "granian._granian")]
#[derive(Clone)]
pub struct UnixListenerSpec {
    inp: (String, i32),
    address: socket2::SockAddr,
    backlog: i32,
    permissions: Option<u32>,
}

impl ListenerSpec {
    pub(crate) fn as_socket(&self) -> Result<Socket> {
        let mut address = self.address;
        if let Some(port) = self.resolved_port.get() {
            address.set_port(*port);
        }

        let socket = Socket::new(self.domain, Type::STREAM, Some(Protocol::TCP))?;

        #[cfg(not(windows))]
        {
            socket.set_reuse_port(true)?;
        }
        #[cfg(target_os = "freebsd")]
        {
            socket.set_reuse_port_lb(true)?;
        }
        socket.set_reuse_address(true)?;
        socket.set_tcp_nodelay(true)?;
        socket.bind(&address.into())?;

        if address.port() == 0
            && let Some(local) = socket.local_addr()?.as_socket()
        {
            _ = self.resolved_port.set(local.port());
        }

        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        socket.listen(self.backlog)?;

        Ok(socket)
    }

    pub(crate) fn as_listener(&self) -> Result<TcpListener> {
        let socket = self.as_socket()?;
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        socket.listen(self.backlog)?;
        Ok(socket.into())
    }

    fn local_port(&self) -> u16 {
        self.resolved_port.get().copied().unwrap_or(self.inp.1)
    }
}

#[pymethods]
impl ListenerSpec {
    #[new]
    fn new(host: String, port: u16, backlog: i32) -> PyResult<Self> {
        let address: std::net::SocketAddr = (host.parse::<IpAddr>()?, port).into();
        let domain = match address {
            std::net::SocketAddr::V4(_) => Domain::IPV4,
            std::net::SocketAddr::V6(_) => Domain::IPV6,
        };
        Ok(Self {
            inp: (host, port, backlog),
            address,
            domain,
            backlog,
            resolved_port: std::sync::OnceLock::new(),
        })
    }

    fn build(&self) -> Result<SocketHolder> {
        SocketHolder::from_spec(self)
    }

    pub fn is_uds(&self) -> bool {
        false
    }

    pub fn __getstate__(&self, py: Python) -> Py<PyAny> {
        (self.inp.0.clone(), self.local_port(), self.inp.2)
            .into_py_any(py)
            .unwrap()
    }
}

#[cfg(unix)]
impl UnixListenerSpec {
    pub(crate) fn as_socket(&self) -> Result<Socket> {
        use std::{fs, os::unix::fs::PermissionsExt};

        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;

        socket.bind(&self.address)?;
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        socket.listen(self.backlog)?;

        if let Some(mode) = self.permissions {
            let socket_path = self.address.as_pathname().unwrap();
            let mut permissions = fs::metadata(socket_path)?.permissions();
            permissions.set_mode(mode);
            fs::set_permissions(socket_path, permissions)?;
        }

        Ok(socket)
    }
}

#[cfg(unix)]
#[pymethods]
impl UnixListenerSpec {
    #[new]
    fn new(bind: String, backlog: i32, permissions: Option<u32>) -> PyResult<Self> {
        let address = socket2::SockAddr::unix(&bind)?;
        Ok(Self {
            inp: (bind, backlog),
            address,
            backlog,
            permissions,
        })
    }

    fn build(&self) -> Result<SocketHolder> {
        SocketHolder::from_unix_spec(self)
    }

    pub fn __getstate__(&self, py: Python) -> Py<PyAny> {
        self.inp.clone().into_py_any(py).unwrap()
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
#[pyclass(frozen, module = "granian._granian")]
pub struct SocketHolder {
    socket: Option<Socket>,
    uds: bool,
    backlog: i32,
    listening: bool,
}

#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
impl SocketHolder {
    fn from_spec(spec: &ListenerSpec) -> Result<Self> {
        let socket = spec.as_socket()?;
        Ok(Self {
            socket: Some(socket),
            uds: false,
            backlog: spec.backlog,
            listening: true,
        })
    }

    fn from_unix_spec(spec: &UnixListenerSpec) -> Result<Self> {
        let socket = spec.as_socket()?;
        Ok(Self {
            socket: Some(socket),
            uds: true,
            backlog: spec.backlog,
            listening: true,
        })
    }

    #[cfg(not(Py_GIL_DISABLED))]
    pub fn as_tcp_listener(&self) -> Result<TcpListener> {
        Ok(self.socket.as_ref().unwrap().try_clone()?.into())
    }

    #[cfg(Py_GIL_DISABLED)]
    pub fn as_tcp_listener(&self) -> Result<TcpListener> {
        Ok(self.socket.as_ref().unwrap().try_clone()?.into())
    }

    #[cfg(not(Py_GIL_DISABLED))]
    pub fn as_unix_listener(&self) -> Result<UnixListener> {
        Ok(self.socket.as_ref().unwrap().try_clone()?.into())
    }

    #[cfg(Py_GIL_DISABLED)]
    pub fn as_unix_listener(&self) -> Result<UnixListener> {
        Ok(self.socket.as_ref().unwrap().try_clone()?.into())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
#[pymethods]
impl SocketHolder {
    #[new]
    #[pyo3(signature = (socket, backlog))]
    pub fn new(socket: &Bound<PyAny>, backlog: i32) -> PyResult<Self> {
        let socket = socket_from_py(socket)?;
        Ok(Self {
            socket: Some(socket.socket),
            uds: socket.uds,
            backlog,
            listening: socket.listening,
        })
    }

    pub fn get_socket(&self, py: Python) -> PyResult<Py<PyAny>> {
        socket_to_py(py, self.socket.as_ref().unwrap().try_clone()?)
    }

    pub fn is_uds(&self) -> bool {
        self.uds
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[pyclass(frozen, module = "granian._granian")]
pub struct SocketHolder {
    socket: Option<Socket>,
    uds: bool,
    backlog: i32,
    listening: bool,
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl SocketHolder {
    fn from_spec(spec: &ListenerSpec) -> Result<Self> {
        let socket = spec.as_socket()?;
        Ok(Self {
            socket: Some(socket),
            uds: false,
            backlog: spec.backlog,
            listening: false,
        })
    }

    fn from_unix_spec(spec: &UnixListenerSpec) -> Result<Self> {
        let socket = spec.as_socket()?;
        Ok(Self {
            socket: Some(socket),
            uds: true,
            backlog: spec.backlog,
            listening: false,
        })
    }

    pub fn as_tcp_listener(&self) -> Result<TcpListener> {
        let socket = self.socket.as_ref().unwrap().try_clone()?;
        if !self.listening {
            socket.listen(self.backlog)?;
        }
        Ok(socket.into())
    }

    pub fn as_unix_listener(&self) -> Result<UnixListener> {
        let socket = self.socket.as_ref().unwrap().try_clone()?;
        if !self.listening {
            socket.listen(self.backlog)?;
        }
        Ok(socket.into())
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[pymethods]
impl SocketHolder {
    #[new]
    #[pyo3(signature = (socket, backlog))]
    pub fn new(socket: &Bound<PyAny>, backlog: i32) -> PyResult<Self> {
        let socket = socket_from_py(socket)?;
        Ok(Self {
            socket: Some(socket.socket),
            uds: socket.uds,
            backlog,
            listening: socket.listening,
        })
    }

    pub fn get_socket(&self, py: Python) -> PyResult<Py<PyAny>> {
        socket_to_py(py, self.socket.as_ref().unwrap().try_clone()?)
    }

    pub fn is_uds(&self) -> bool {
        self.uds
    }
}

#[cfg(windows)]
#[pyclass(frozen, module = "granian._granian")]
pub struct SocketHolder {
    socket: Socket,
    uds: bool,
    backlog: i32,
    listening: bool,
}

#[cfg(windows)]
impl SocketHolder {
    fn from_spec(spec: &ListenerSpec) -> Result<Self> {
        let socket = spec.as_socket()?;
        Ok(Self {
            socket,
            uds: false,
            backlog: spec.backlog,
            listening: true,
        })
    }

    pub fn as_tcp_listener(&self) -> Result<TcpListener> {
        Ok(self.socket.try_clone()?.into())
    }
}

#[cfg(windows)]
#[pymethods]
impl SocketHolder {
    #[new]
    #[pyo3(signature = (socket, backlog))]
    pub fn new(socket: &Bound<PyAny>, backlog: i32) -> PyResult<Self> {
        let socket = socket_from_py(socket)?;
        Ok(Self {
            socket: socket.socket,
            uds: socket.uds,
            backlog,
            listening: socket.listening,
        })
    }

    pub fn get_socket(&self, py: Python) -> PyResult<Py<PyAny>> {
        socket_to_py(py, self.socket.try_clone()?)
    }

    pub fn is_uds(&self) -> bool {
        false
    }
}

pub(crate) fn init_pymodule(module: &Bound<PyModule>) -> PyResult<()> {
    module.add_class::<ListenerSpec>()?;
    module.add_class::<SocketHolder>()?;
    #[cfg(unix)]
    module.add_class::<UnixListenerSpec>()?;

    Ok(())
}
