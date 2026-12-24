#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "the access control list of macOS is only reachable through its C library"
)]
mod macos {
    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::ptr;

    /// `ACL_TYPE_EXTENDED` in `sys/acl.h`, the only type macOS supports.
    const EXTENDED: c_uint = 0x100;

    unsafe extern "C" {
        fn acl_get_fd_np(file: c_int, kind: c_uint) -> *mut c_void;
        fn acl_to_text(list: *mut c_void, length: *mut isize) -> *mut c_char;
        fn acl_free(object: *mut c_void) -> c_int;
    }

    /// An object that `acl_free` has to release.
    struct Owned(*mut c_void);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the pointer came from a function that hands over an object
            // for `acl_free`, is not null, and is released only here.
            unsafe { acl_free(self.0) };
        }
    }

    pub(crate) fn read(file: &OwnedFd) -> io::Result<Option<Vec<u8>>> {
        // SAFETY: the descriptor is open for the whole call, and the function
        // takes no pointer.
        let list = unsafe { acl_get_fd_np(file.as_raw_fd(), EXTENDED) };
        if list.is_null() {
            let error = io::Error::last_os_error();
            let has_none = matches!(
                rustix::io::Errno::from_io_error(&error),
                Some(rustix::io::Errno::NOENT | rustix::io::Errno::NOTSUP)
            );
            return if has_none { Ok(None) } else { Err(error) };
        }
        let list = Owned(list);
        // SAFETY: `list` is a valid list, and a null length means that the length
        // is not wanted.
        let text = unsafe { acl_to_text(list.0, ptr::null_mut()) };
        if text.is_null() {
            return Err(io::Error::last_os_error());
        }
        let text = Owned(text.cast());
        // SAFETY: the function returned a string that ends in a null byte, which
        // lives until `text` is dropped after the copy.
        let text = unsafe { CStr::from_ptr(text.0.cast()) };
        Ok(Some(text.to_bytes().to_vec()))
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::read;

/// On Linux the access control list is an extended attribute, which is
/// compared with the others.
#[cfg(target_os = "linux")]
#[expect(clippy::unnecessary_wraps, reason = "the signature is that of macOS")]
pub(crate) fn read(_: &std::os::fd::OwnedFd) -> std::io::Result<Option<Vec<u8>>> {
    Ok(None)
}
