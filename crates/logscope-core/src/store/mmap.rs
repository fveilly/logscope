//! Read-only memory maps of persisted index files (ADR-0022).
//!
//! The only unsafe code of `logscope-core`. A map is created over a whole index file that
//! LogScope wrote itself (temporary name, then atomic rename) in its private cache directory,
//! and only after the file's digest and structure were verified. Index files are never
//! modified in place: a rebuild writes a new file and renames it. On Windows a mapped file can
//! be neither truncated nor replaced; on Linux a replacement leaves the mapped inode intact.

#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::sync::Arc;

#[cfg(target_endian = "big")]
compile_error!(
    "index files are little-endian and mapped as-is: big-endian targets are not supported"
);

/// A read-only view of a whole file.
#[derive(Debug)]
pub struct Mmap {
    ptr: *const u8,
    len: usize,
}

// SAFETY: the view is read-only and never mutated after creation; reading the same bytes
// from several threads is sound.
unsafe impl Send for Mmap {}
// SAFETY: as above, shared references only ever read.
unsafe impl Sync for Mmap {}

impl Mmap {
    /// Maps an open file read-only (the handle must allow reading). Mapping the handle that
    /// was verified, rather than reopening a path, guarantees that the bytes mapped are the
    /// bytes checked. An empty file is refused (nothing to map).
    pub fn map(file: &File) -> io::Result<Mmap> {
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| io::Error::other("index file larger than the address space"))?;
        if len == 0 {
            return Err(io::Error::other("empty index file"));
        }
        let ptr = map(file, len)?;
        Ok(Mmap { ptr, len })
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is the start of a live read-only mapping of `len` bytes, released only
        // in `drop`; the returned slice borrows `self`, so it cannot outlive the mapping.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[cfg(unix)]
fn map(file: &File, len: usize) -> io::Result<*const u8> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: a null hint lets the kernel choose the address; the descriptor is open for
    // reading and `len` is the file's size. The result is checked against MAP_FAILED.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr as *const u8)
}

#[cfg(windows)]
fn map(file: &File, _len: usize) -> io::Result<*const u8> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
    };
    // SAFETY: the file handle is valid for the duration of the call; null attributes, a zero
    // size (the whole file) and a null name create an anonymous read-only mapping object.
    let mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        )
    };
    if mapping.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `mapping` is the valid mapping object created above; offset 0 and size 0 map
    // the whole file read-only.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
    let error = io::Error::last_os_error();
    // SAFETY: the view keeps its own reference to the mapping object, which can be closed.
    unsafe { CloseHandle(mapping) };
    if view.Value.is_null() {
        return Err(error);
    }
    Ok(view.Value as *const u8)
}

impl Drop for Mmap {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: `ptr` and `len` describe the mapping created in `open`, unmapped only here;
        // no slice borrowed from it can outlive `self`.
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
        #[cfg(windows)]
        // SAFETY: as above, `ptr` is the base address returned by MapViewOfFile.
        unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.ptr as *mut core::ffi::c_void,
                },
            );
        }
    }
}

/// Element types a column can hold: plain little-endian integers, any bit pattern valid.
pub trait Pod: Copy + Default + PartialEq + std::fmt::Debug + 'static {
    const SIZE: usize;
    fn write_le(values: &[Self], out: &mut Vec<u8>);
}

macro_rules! pod {
    ($($t:ty),*) => {$(
        impl Pod for $t {
            const SIZE: usize = std::mem::size_of::<$t>();
            fn write_le(values: &[Self], out: &mut Vec<u8>) {
                for v in values {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    )*};
}
pod!(u8, u16, u32, u64, i64);

/// A typed column inside a map, kept alive by its own reference to the map.
#[derive(Clone)]
pub struct MappedSlice<T: Pod> {
    /// Never read: owning it keeps the mapping alive as long as `ptr` is used.
    #[allow(dead_code)]
    map: Arc<Mmap>,
    ptr: *const T,
    len: usize,
}

// SAFETY: the pointed-to bytes are read-only and live as long as the `Arc<Mmap>` held here.
unsafe impl<T: Pod> Send for MappedSlice<T> {}
// SAFETY: as above, only shared reads.
unsafe impl<T: Pod> Sync for MappedSlice<T> {}

impl<T: Pod> MappedSlice<T> {
    /// `len` elements at byte `offset` of `map`.
    ///
    /// Panics if the range is out of bounds or misaligned; callers compute both from a
    /// verified file layout.
    pub fn new(map: &Arc<Mmap>, offset: usize, len: usize) -> Self {
        let bytes = &map.as_slice()[offset..offset + len * T::SIZE];
        assert_eq!(
            bytes.as_ptr() as usize % std::mem::align_of::<T>(),
            0,
            "misaligned index column"
        );
        MappedSlice {
            map: Arc::clone(map),
            ptr: bytes.as_ptr().cast::<T>(),
            len,
        }
    }

    pub fn as_slice(&self) -> &[T] {
        // SAFETY: `new` checked that the range is in bounds and aligned; `T` is a plain
        // integer for which every bit pattern is valid, and the little-endian file layout
        // matches the (little-endian) target. `self.map` keeps the mapping alive for the
        // lifetime of the returned borrow.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}
