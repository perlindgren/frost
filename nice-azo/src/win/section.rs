//! The one page of memory every process using this device shares.

#![allow(unsafe_code, reason = "a page another process maps beside this one")]

use crate::bus::{Bus, SECTION_BYTES};
use crate::config::SECTION_NAME;
use std::ptr::NonNull;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, FALSE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::PCWSTR;

/// The descriptor the section is created with.
///
/// `IU` is the interactive logon SID, `SY` the system account: whoever is logged into the
/// session, and the services that might host a DAW, may map it read-write. Read-*write* and
/// not read-only because a reader writes its own progress into the reader table — that table
/// is the reason `nice-azo-ctl watch` can tell a user *which* of their applications stopped
/// keeping up.
///
/// The alternative — the default descriptor — works until the rack is started elevated and OBS
/// is not, at which point a lower-integrity client cannot get write access to a
/// higher-integrity object and the device reads as silent with nothing to say about it. A
/// driver's failure mode should be a sentence, not a hum.
const SDDL: &str = "D:(A;;GA;;;IU)(A;;GA;;;SY)";

/// The mapped section, and the handle it was mapped from. Owned by one instance; dropped when
/// that instance's host releases the driver object — and the kernel counts the references, so
/// the last process to let go is the one that frees it and no protocol has to negotiate who
/// creates it.
pub struct Section {
    handle: HANDLE,
    view: NonNull<u8>,
}

impl Section {
    /// Creates the section or opens the one another process already made. The first caller
    /// also decides the security descriptor, because that is a property of creation and not of
    /// opening: starting OBS alone, before the rack, would leave a default-descriptor section
    /// alive until the last process let go of it. `README.md` carries that as a known wrinkle
    /// rather than a solved problem.
    pub fn open_or_create() -> Result<Self, String> {
        let sddl: Vec<u16> = SDDL.encode_utf16().chain(std::iter::once(0)).collect();
        let named: Vec<u16> = SECTION_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            // SAFETY: `sddl` is a NUL-terminated descriptor string in the form the function
            // documents, and both out-parameters are writable for the duration of the call.
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
            .map_err(|e| format!("the security descriptor {SDDL} was refused: {e}"))?;
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: FALSE,
        };
        let handle = unsafe {
            // SAFETY: `named` outlives the call; `attributes` points at a live descriptor; a
            // page-file-backed mapping (`INVALID_HANDLE_VALUE`) with a size and no file is the
            // documented way to share anonymous memory.
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&attributes),
                PAGE_READWRITE,
                0,
                SECTION_BYTES as u32,
                PCWSTR(named.as_ptr()),
            )
        }
        .map_err(|e| format!("could not create the section {SECTION_NAME}: {e}"));
        unsafe {
            // SAFETY: freeing a descriptor this function allocated, exactly once, on every
            // path after it has been used or a later call has failed.
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        let handle = handle?;
        let view = unsafe {
            // SAFETY: mapping the whole object read-write from a live handle.
            MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, SECTION_BYTES)
        };
        let view = NonNull::new(view.Value.cast())
            .ok_or_else(|| String::from("MapViewOfFile returned nothing"))?;
        Ok(Self { handle, view })
    }

    /// The mapped bytes, as a borrow of the mapping so nothing can outlive it.
    ///
    /// # Safety of the callers
    ///
    /// The region is `SECTION_BYTES` long and 64-byte aligned: the mapping was created with
    /// that size, and a view of a whole section begins on a page boundary, so every alignment
    /// [`crate::bus::Region`] needs holds by construction. A caller must not hold this borrow
    /// past the mapping, and must not read `&mut` here as uniqueness *across processes* — the
    /// note at the head of [`crate::bus`] is what that part of the design rests on.
    pub fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: as stated above.
        unsafe { std::slice::from_raw_parts_mut(self.view.as_ptr().cast(), SECTION_BYTES) }
    }

    /// The same page seen shared, which is all a reader and a report need — and the form that
    /// can exist while a writer does.
    pub fn view(&self) -> &[u8] {
        // SAFETY: as in `bytes`, with a shared borrow instead.
        unsafe { std::slice::from_raw_parts(self.view.as_ptr().cast(), SECTION_BYTES) }
    }

    /// A [`Bus`] handle for this mapping: the same page as [`Section::bytes`], but carried by
    /// value instead of borrowed, which is the only way to give the region to the clock thread
    /// and keep the mapping itself in `State` (`bus`'s type note says why the borrow cannot
    /// work). The address of a view of a whole section never changes for the view's life, so
    /// the handle stays honest as long as this `Section` outlives it — which is enforced by
    /// `State`'s destructor joining the clock thread before it unmaps.
    pub fn bus(&self) -> Bus {
        // SAFETY: `view` is the base of a live mapping of `SECTION_BYTES` bytes, made by this
        // constructor and unmapped by this type's `Drop`; the alignment `Region` needs holds
        // for the same reason `bytes` gives.
        unsafe { Bus::new(self.view, SECTION_BYTES) }
    }
}

/// A read-only look at the page, for a program that is not part of the audio.
///
/// This type exists because `nice-azo-ctl status` used [`Section::open_or_create`] and so
/// *created the page it had come to look at*. That collapsed three states into one printed
/// sentence — nobody has the device; the rack is between streams and the page went away with the
/// stream that owned it; this program is alone in a session of its own — and "idle" is the wrong
/// word for the second of them. That second state is not hypothetical: it is what a user saw on
/// this machine when they ran `status` seconds after pressing Apply and were told `no application
/// has opened the device yet` about a rack that was reopening its stream at that moment. The
/// window is `nice-rack/src/runtime.rs:2383-2416`'s: the old stream is dropped, every ASIO driver
/// in the registry is enumerated to build a snapshot, and the new stream is opened after that.
///
/// Making a page is therefore not something this can do: `OpenFileMappingW` with no create, and
/// `None` when the name resolves to nothing. It has no `bytes` and no `bus` either, so a caller
/// that meant to write cannot reach a mapping it was only allowed to read.
pub struct Peek {
    handle: HANDLE,
    view: NonNull<u8>,
}

impl Peek {
    /// The bus if somebody has it open, and `None` if they have not. Named `look` rather than
    /// `open` because [`Section::open_or_create`] is the call that *makes* a page, and the whole
    /// point of this type is that it cannot.
    pub fn look() -> Result<Option<Self>, String> {
        let named: Vec<u16> = SECTION_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            // SAFETY: `named` is NUL-terminated UTF-16 that outlives the call, and read access is
            // what a report needs. The binding takes `bInheritHandle` as a plain `bool`.
            OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(named.as_ptr()))
        };
        let handle = match handle {
            Ok(handle) => handle,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(None),
            Err(e) => return Err(format!("could not open the section {SECTION_NAME}: {e}")),
        };
        let view = unsafe {
            // SAFETY: a live handle, the whole object, read only.
            MapViewOfFile(handle, FILE_MAP_READ, 0, 0, SECTION_BYTES)
        };
        let view = match NonNull::new(view.Value.cast()) {
            Some(view) => view,
            None => {
                unsafe {
                    // SAFETY: the handle came from the call above and this view never was made,
                    // so only the handle is this function's to close.
                    let _ = CloseHandle(handle);
                }
                return Err(String::from("MapViewOfFile returned nothing"));
            }
        };
        Ok(Some(Self { handle, view }))
    }

    /// The mapped bytes, shared: enough for [`crate::bus::report`] and nothing more.
    ///
    /// # Safety of the callers
    ///
    /// As [`Section::view`]: the region is `SECTION_BYTES` long and 64-byte aligned because a view
    /// of a whole section begins on a page boundary.
    pub fn view(&self) -> &[u8] {
        // SAFETY: as in `Section::view`, and the mapping is read-only on top of that.
        unsafe { std::slice::from_raw_parts(self.view.as_ptr().cast(), SECTION_BYTES) }
    }
}

impl Drop for Peek {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: the pair came from `MapViewOfFile` on this handle, in that order.
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.as_ptr().cast(),
            });
            let _ = CloseHandle(self.handle);
        }
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: the view came from `MapViewOfFile` on this handle and is unmapped before
            // the handle it belongs to is closed; `MEMORY_MAPPED_VIEW_ADDRESS` is a transparent
            // wrapper over the same pointer.
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.as_ptr().cast(),
            });
            let _ = CloseHandle(self.handle);
        }
    }
}
