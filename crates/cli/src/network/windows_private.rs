//! Owner-only protected DACL on worker credentials. Install it on the open handle before
//! writing secret bytes. New files also inherit the private directory ACL.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
    ptr,
};

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        s: *const u16,
        revision: u32,
        sd: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn GetSecurityDescriptorDacl(
        sd: *mut c_void,
        present: *mut i32,
        acl: *mut *mut c_void,
        defaulted: *mut i32,
    ) -> i32;
    fn SetSecurityInfo(
        handle: *mut c_void,
        kind: i32,
        flags: u32,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(ptr: *mut c_void) -> *mut c_void;
}

pub fn directory(path: &Path) -> Result<()> {
    // WRITE_DAC | READ_CONTROL | FILE_READ_ATTRIBUTES; open the directory itself.
    let file = OpenOptions::new()
        .access_mode(0x0006_0080)
        .custom_flags(0x0220_0000)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & 0x400 == 0,
        "worker state must be a regular directory"
    );
    protect(&file, true)
}

pub fn secret(file: &File) -> Result<()> {
    protect(file, false)
}

fn protect(file: &File, dir: bool) -> Result<()> {
    let sddl = if dir {
        "D:P(A;OICI;FA;;;OW)"
    } else {
        "D:P(A;;FA;;;OW)"
    };
    let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut descriptor = ptr::null_mut();
    // Windows allocates the self-relative descriptor (including its ACL) with LocalAlloc.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("build private worker ACL");
    }
    let mut present = 0;
    let mut acl = ptr::null_mut();
    let mut defaulted = 0;
    let result = (|| {
        let ok = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted)
        };
        ensure!(
            ok != 0 && present != 0 && !acl.is_null(),
            "invalid owner-only ACL"
        );
        // SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION.
        let code = unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                1,
                0x8000_0004,
                ptr::null_mut(),
                ptr::null_mut(),
                acl,
                ptr::null_mut(),
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32)).context("secure worker state");
        }
        Ok(())
    })();
    unsafe {
        LocalFree(descriptor);
    }
    result
}
