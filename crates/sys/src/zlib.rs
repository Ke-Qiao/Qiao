//! Bounded decompression of a single zlib stream.
use anyhow::{Result, ensure};
use std::ffi::{c_int, c_ulong};

#[cfg(not(target_os = "linux"))]
#[link(name = "z")]
unsafe extern "C" {
    fn uncompress2(
        dest: *mut u8,
        dest_len: *mut c_ulong,
        src: *const u8,
        src_len: *mut c_ulong,
    ) -> c_int;
}

#[cfg(target_os = "linux")]
type Uncompress2 = unsafe extern "C" fn(*mut u8, *mut c_ulong, *const u8, *mut c_ulong) -> c_int;

#[cfg(target_os = "linux")]
fn system_uncompress2() -> Result<Uncompress2> {
    use std::sync::OnceLock;

    static FUNCTION: OnceLock<Result<Uncompress2, &'static str>> = OnceLock::new();
    let function = FUNCTION.get_or_init(|| {
        // Keep the successful library handle open for the lifetime of the cached function.
        let lib = unsafe { libc::dlopen(c"libz.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err(
                "loading libz.so.1 failed; Git pack validation requires zlib 1.2.9 or later",
            );
        }
        let symbol = unsafe { libc::dlsym(lib, c"uncompress2".as_ptr()) };
        if symbol.is_null() {
            unsafe { libc::dlclose(lib) };
            return Err(
                "libz.so.1 lacks uncompress2; Git pack validation requires zlib 1.2.9 or later",
            );
        }
        // Uncompress2 matches the signature exported by zlib for this symbol.
        Ok(unsafe { std::mem::transmute::<*mut libc::c_void, Uncompress2>(symbol) })
    });
    function
        .as_ref()
        .copied()
        .map_err(|msg| anyhow::anyhow!("{msg}"))
}

/// Return the number of source bytes consumed and destination bytes written.
pub fn decompress(source: &[u8], destination: &mut [u8]) -> Result<(usize, usize)> {
    #[cfg(target_os = "linux")]
    let uncompress2 = system_uncompress2()?;
    let mut consumed = c_ulong::try_from(source.len())?;
    let mut written = c_ulong::try_from(destination.len())?;
    // The two slices cover the exact input and output sizes advertised to zlib.
    let rc = unsafe {
        uncompress2(
            destination.as_mut_ptr(),
            &mut written,
            source.as_ptr(),
            &mut consumed,
        )
    };
    ensure!(rc == 0, "invalid zlib pack object");
    Ok((consumed as usize, written as usize))
}
