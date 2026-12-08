use core::{
    ffi::CStr,
    ptr::{self, NonNull},
};
use obelisk_abi::raw::{
    ENVIRONMENT_GET_VFS_INTERFACE, EnvironmentFn, RetroVfsFileHandle, RetroVfsInterfaceInfo,
    VFS_FILE_ACCESS_HINT_NONE, VFS_FILE_ACCESS_READ, VFS_SEEK_POSITION_START, VfsClose, VfsOpen,
    VfsPosition, VfsRead, VfsSeek,
};
use obelisk_media::{MediaError, MediaResult, ReadAt, Source};

#[derive(Clone, Copy)]
pub(super) struct FrontendVfs {
    open: VfsOpen,
    close: VfsClose,
    size: VfsPosition,
    tell: Option<VfsPosition>,
    seek: VfsSeek,
    read: VfsRead,
}

impl FrontendVfs {
    pub(super) fn negotiate(env: EnvironmentFn) -> Option<Self> {
        let mut info = RetroVfsInterfaceInfo {
            required_interface_version: 1,
            iface: ptr::null_mut(),
        };
        if !unsafe { env(ENVIRONMENT_GET_VFS_INTERFACE, (&raw mut info).cast()) }
            || info.required_interface_version < 1
        {
            return None;
        }
        let v1 = unsafe { info.iface.as_ref()? };
        Some(Self {
            open: v1.open?,
            close: v1.close?,
            size: v1.size?,
            tell: v1.tell,
            seek: v1.seek?,
            read: v1.read?,
        })
    }
}

pub(super) struct File {
    vfs: FrontendVfs,
    handle: NonNull<RetroVfsFileHandle>,
    length: u64,
    position: Option<u64>,
}

// The file exclusively owns its handle. The session serializes seek/read/close,
// including when the frontend moves its Libretro callbacks between threads.
unsafe impl Send for File {}

impl Source for FrontendVfs {
    type File = File;

    fn open(&self, path: &CStr) -> MediaResult<File> {
        let handle = unsafe {
            (self.open)(
                path.as_ptr(),
                VFS_FILE_ACCESS_READ,
                VFS_FILE_ACCESS_HINT_NONE,
            )
        };
        let mut file = File {
            vfs: *self,
            handle: NonNull::new(handle).ok_or(MediaError::Io)?,
            length: 0,
            position: None,
        };
        file.length = u64::try_from(unsafe { (self.size)(handle) }).map_err(|_| MediaError::Io)?;
        Ok(file)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            (self.vfs.close)(self.handle.as_ptr());
        }
    }
}

impl ReadAt for File {
    fn byte_len(&self) -> u64 {
        self.length
    }

    fn read_exact_at(&mut self, offset: u64, mut dst: &mut [u8]) -> MediaResult<()> {
        let end = offset
            .checked_add(dst.len() as u64)
            .filter(|n| *n <= self.length)
            .ok_or(MediaError::Truncated)?;
        if dst.is_empty() {
            return Ok(());
        }
        let handle = self.handle.as_ptr();
        if self.position.take() != Some(offset) {
            let target = i64::try_from(offset).map_err(|_| MediaError::Limit)?;
            let pos = unsafe { (self.vfs.seek)(handle, target, VFS_SEEK_POSITION_START) };
            if pos < 0
                || (pos != target
                    && !self
                        .vfs
                        .tell
                        .is_some_and(|tell| unsafe { tell(handle) == target }))
            {
                return Err(MediaError::Io);
            }
        }
        while !dst.is_empty() {
            let count =
                unsafe { (self.vfs.read)(handle, dst.as_mut_ptr().cast(), dst.len() as u64) };
            let count = usize::try_from(count).map_err(|_| MediaError::Io)?;
            if count == 0 {
                return Err(MediaError::Truncated);
            }
            dst = dst.get_mut(count..).ok_or(MediaError::Io)?;
        }
        self.position = Some(end);
        Ok(())
    }
}
