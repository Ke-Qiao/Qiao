//! Small blocking adapter for the installed OpenSSL ABI. Each stream owns its SSL object
//! and borrows the socket until SSL_free. The process-wide library handle is never unloaded.
use anyhow::{Result, ensure};
use nix::libc;
use qiao_protocol::crypto::sha256_hex;
use std::{
    ffi::{CString, c_char, c_int, c_long, c_void},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::OnceLock,
};

type Handle = *mut c_void;
type Method = unsafe extern "C" fn() -> Handle;

macro_rules! symbols {
    ($($name:ident : ($($arg:ty),*) -> $ret:ty),+ $(,)?) => {
        #[allow(non_snake_case)]
        struct Api { $( $name: unsafe extern "C" fn($($arg),*) -> $ret, )+ }
        impl Api {
            unsafe fn resolve(lib: Handle) -> Result<Self> {
                Ok(Self { $($name: {
                    let symbol = unsafe { libc::dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast()) };
                    ensure!(!symbol.is_null(), "system TLS library lacks {}", stringify!($name));
                    // Each signature below matches the corresponding public OpenSSL C declaration.
                    unsafe { std::mem::transmute::<Handle, unsafe extern "C" fn($($arg),*) -> $ret>(symbol) }
                },)+ })
            }
        }
    }
}

symbols! {
    TLS_server_method: () -> Handle, TLS_client_method: () -> Handle,
    SSL_CTX_new: (Handle) -> Handle, SSL_CTX_free: (Handle) -> (),
    SSL_CTX_ctrl: (Handle,c_int,c_long,Handle) -> c_long,
    SSL_CTX_use_certificate_chain_file: (Handle,*const c_char) -> c_int,
    SSL_CTX_use_PrivateKey_file: (Handle,*const c_char,c_int) -> c_int,
    SSL_CTX_check_private_key: (Handle) -> c_int,
    SSL_new: (Handle) -> Handle, SSL_free: (Handle) -> (),
    SSL_set_fd: (Handle,c_int) -> c_int, SSL_accept: (Handle) -> c_int, SSL_connect: (Handle) -> c_int,
    SSL_read: (Handle,Handle,c_int) -> c_int, SSL_write: (Handle,*const c_void,c_int) -> c_int,
    SSL_shutdown: (Handle) -> c_int, SSL_get_error: (Handle,c_int) -> c_int,
    SSL_get0_peer_certificate: (Handle) -> Handle, X509_get_X509_PUBKEY: (Handle) -> Handle,
    i2d_X509_PUBKEY: (Handle,*mut *mut u8) -> c_int,
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        for path in [
            c"/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib",
            c"/usr/local/opt/openssl@3/lib/libssl.3.dylib",
            c"libssl.so.3",
            c"libssl.3.dylib",
        ] {
            // RTLD_LOCAL keeps the system TLS implementation out of other dependencies' namespace.
            let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !lib.is_null() {
                match unsafe { Api::resolve(lib) } {
                    Ok(api) => return Ok(api),
                    Err(_) => unsafe {
                        libc::dlclose(lib);
                    },
                }
            }
        }
        Err("system OpenSSL 3 TLS library unavailable".to_owned())
    })
    .as_ref()
    .map_err(|e| anyhow::anyhow!("{e}"))
}

pub fn available() -> bool {
    api().is_ok()
}

struct ContextHandle(&'static Api, Handle);

impl ContextHandle {
    fn new(api: &'static Api, method: Method) -> Result<Self> {
        let raw = unsafe { (api.SSL_CTX_new)(method()) };
        ensure!(!raw.is_null(), "TLS context allocation failed");
        let ctx = Self(api, raw);
        // SSL_CTX_set_min_proto_version(TLS1_2_VERSION) is a public header macro.
        ensure!(
            unsafe { (api.SSL_CTX_ctrl)(raw, 123, 0x0303, ptr::null_mut()) } == 1,
            "TLS version configuration failed"
        );
        Ok(ctx)
    }
}

impl Drop for ContextHandle {
    fn drop(&mut self) {
        unsafe { (self.0.SSL_CTX_free)(self.1) }
    }
}

pub struct Stream<S> {
    api: &'static Api,
    ssl: Handle,
    _socket: S,
}

impl<S: AsRawFd> Stream<S> {
    fn new(ctx: &ContextHandle, socket: S) -> Result<Self> {
        let api = ctx.0;
        let ssl = unsafe { (api.SSL_new)(ctx.1) };
        ensure!(!ssl.is_null(), "TLS stream allocation failed");
        let fd = socket.as_raw_fd();
        let stream = Self {
            api,
            ssl,
            _socket: socket,
        };
        ensure!(
            unsafe { (api.SSL_set_fd)(ssl, fd) } == 1,
            "attach TLS socket"
        );
        Ok(stream)
    }

    pub fn accept(socket: S, cert: &Path, key: &Path) -> Result<Self> {
        let api = api()?;
        let ctx = ContextHandle::new(api, api.TLS_server_method)?;
        let (cert, key) = (
            CString::new(cert.as_os_str().as_bytes())?,
            CString::new(key.as_os_str().as_bytes())?,
        );
        ensure!(
            unsafe {
                (api.SSL_CTX_use_certificate_chain_file)(ctx.1, cert.as_ptr()) == 1
                    && (api.SSL_CTX_use_PrivateKey_file)(ctx.1, key.as_ptr(), 1) == 1
                    && (api.SSL_CTX_check_private_key)(ctx.1) == 1
            },
            "invalid Hub TLS certificate or key"
        );
        let stream = Self::new(&ctx, socket)?;
        ensure!(
            unsafe { (api.SSL_accept)(stream.ssl) } == 1,
            "TLS handshake failed"
        );
        Ok(stream)
    }

    pub fn connect(socket: S, pins: &[String]) -> Result<Self> {
        let api = api()?;
        let ctx = ContextHandle::new(api, api.TLS_client_method)?;
        let stream = Self::new(&ctx, socket)?;
        ensure!(
            unsafe { (api.SSL_connect)(stream.ssl) } == 1,
            "TLS handshake failed"
        );
        // All pointers below are owned by this live TLS connection. Hash DER SubjectPublicKeyInfo,
        // including its algorithm identifier. No application byte is written before this check.
        let cert = unsafe { (api.SSL_get0_peer_certificate)(stream.ssl) };
        ensure!(!cert.is_null(), "Hub did not present a certificate");
        let key = unsafe { (api.X509_get_X509_PUBKEY)(cert) };
        ensure!(!key.is_null(), "Hub certificate has no SPKI");
        let len = unsafe { (api.i2d_X509_PUBKEY)(key, ptr::null_mut()) };
        ensure!((1..=16384).contains(&len), "invalid Hub SPKI");
        let mut der = vec![0; len as usize];
        ensure!(
            unsafe { (api.i2d_X509_PUBKEY)(key, &mut der.as_mut_ptr()) } == len,
            "encode Hub SPKI"
        );
        let fingerprint = format!("sha256:{}", sha256_hex(&der));
        ensure!(pins.contains(&fingerprint), "Hub SPKI pin mismatch");
        Ok(stream)
    }
}

impl<S> Drop for Stream<S> {
    fn drop(&mut self) {
        unsafe {
            (self.api.SSL_shutdown)(self.ssl);
            (self.api.SSL_free)(self.ssl);
        }
    }
}
impl<S> Read for Stream<S> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let n = unsafe {
            (self.api.SSL_read)(
                self.ssl,
                b.as_mut_ptr().cast(),
                b.len().min(c_int::MAX as usize) as c_int,
            )
        };
        if n > 0 {
            return Ok(n as usize);
        }
        let err = unsafe { (self.api.SSL_get_error)(self.ssl, n) };
        if err == 6 {
            Ok(0)
        } else {
            Err(io::Error::other(format!("TLS read failed ({err})")))
        }
    }
}
impl<S> Write for Stream<S> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let n = unsafe {
            (self.api.SSL_write)(
                self.ssl,
                b.as_ptr().cast(),
                b.len().min(c_int::MAX as usize) as c_int,
            )
        };
        if n > 0 {
            Ok(n as usize)
        } else {
            Err(io::Error::other("TLS write failed"))
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
