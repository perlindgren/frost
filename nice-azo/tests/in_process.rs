#![cfg(windows)]
#![allow(
    unsafe_code,
    reason = "calling a raw vtable across a module boundary is the point"
)]

//! The proof that the hand-written declaration is the interface a host walks.
//!
//! `tests/abi.rs` checks the sizes. This checks the *calls*: it loads the built DLL the way
//! `CoCreateInstance` would, asks its class factory for an object, and walks the vtable by slot
//! — `init`, `getDriverName`, `getChannels`, `getBufferSize`, `canSampleRate`, `getLatencies`,
//! `getChannelInfo`, `getClockSources`, `future`, `createBuffers` — reading the answers back
//! across a module boundary. A slot in the wrong place in `sys::DriverVtbl` is invisible to
//! every other test in this crate and obvious in this one: a latency answering a buffer ladder,
//! or a refusal where a name should be.
//!
//! It does not need the device registered, and it does not need any audio on the machine,
//! because it goes straight to the export that `CoCreateInstance` would have looked up in
//! `HKLM`. It does need the DLL built, which is why it is ignored by default:
//!
//! ```text
//! cargo build -p nice-azo
//! cargo test -p nice-azo --test in_process -- --ignored
//! ```
//!
//! Nothing here frees anything the DLL allocated, and nothing the DLL frees was allocated by
//! this test: each module has its own C runtime, so a pointer that outlives the call that
//! handed it over is how a driver ends up in somebody else's heap. The object is released
//! through its own vtable, and the DLL frees it in the runtime that made it.

use niceazo::sys::{
    Bool, BufferInfo, CLSID_NICE_AZO, Callbacks, ChannelInfo, ClockSource, DriverVtbl, Guid,
    HResult, IID_ICLASS_FACTORY, ResultCode, Split64, Time,
};
use niceazo::win::object::FactoryVtbl;
use std::ffi::{CString, c_long, c_void};
use std::path::PathBuf;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_FLAGS, LoadLibraryExW};
use windows::core::{PCSTR, PCWSTR};

/// Finds the built DLL by walking up from this test's own executable.
///
/// The search rather than a fixed relative path: the layout under `target/` is not this crate's
/// to assume, and a test that fails because it guessed where its own build put a file is a test
/// that will be "fixed" by deleting it. What is stable is that the cdylib is in the profile
/// directory and this executable is somewhere below it.
fn dll() -> Option<PathBuf> {
    let mut dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    for _ in 0..6 {
        for name in ["niceazo.dll", "libniceazo.dll"] {
            let candidate = dir.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

/// A mapped image, unmapped on the way out.
struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: the handle came from `LoadLibraryExW` in this process, and every object
            // made from the image was released before this point — the tests below hold theirs
            // in values that drop before the `Library` they were loaded from.
            let _ = FreeLibrary(self.0);
        }
    }
}

fn load() -> Library {
    let Some(path) = dll() else {
        panic!("no niceazo.dll next to the test's profile: run `cargo build -p nice-azo` first");
    };
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    match unsafe {
        // SAFETY: `wide` is a NUL-terminated path that outlives the call, and no flags are
        // set, so this is the ordinary "map this image and run its entry point".
        LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_FLAGS(0))
    } {
        Ok(module) => Library(module),
        Err(e) => panic!("{} would not load: {e}", path.display()),
    }
}

fn export(module: HMODULE, name: &str) -> Option<*mut c_void> {
    let name = CString::new(name).ok()?;
    unsafe {
        // SAFETY: the name is NUL-terminated and outlives the call; the answer is only ever
        // turned into the function pointer the export is documented to be.
        GetProcAddress(module, PCSTR(name.as_ptr().cast())).map(|address| address as *mut c_void)
    }
}

/// Every no-op a host is allowed to hand a driver: a `Callbacks` of nulls would be a jump to
/// address zero the moment a driver tried to use it, and the point of passing this struct in
/// the `createBuffers` call below is that the driver reads it without falling over.
unsafe extern "system" fn switch(_index: c_long, _direct: Bool) {}
unsafe extern "system" fn rate(_hertz: f64) {}
unsafe extern "system" fn message(
    _selector: c_long,
    _value: c_long,
    _message: *const c_void,
    _opt: *const f64,
) -> c_long {
    0
}
unsafe extern "system" fn timed(_params: *mut Time, _index: c_long, _direct: Bool) -> *mut Time {
    std::ptr::null_mut()
}

fn callbacks() -> Callbacks {
    Callbacks {
        buffer_switch: switch,
        sample_rate_did_change: rate,
        asio_message: message,
        buffer_switch_time_info: timed,
    }
}

/// One driver object, obtained the way a host obtains one.
struct Object {
    this: *mut c_void,
    vtable: *const DriverVtbl,
}

impl Drop for Object {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: the last reference this test holds, and `release` in the DLL frees the
            // object with the allocator that made it.
            ((&*self.vtable).release)(self.this);
        }
    }
}

/// `DllGetClassObject`, then `IClassFactory::CreateInstance`, then one driver object.
fn create() -> (Library, Object) {
    let library = load();
    let get_class_object = export(library.0, "DllGetClassObject")
        .expect("the cdylib exports DllGetClassObject or it is not a COM server");
    // Address-of a const would be address-of a temporary, so the two ids this call passes
    // by pointer are given storage of their own for the duration of it.
    let clsid = CLSID_NICE_AZO;
    let class_factory = IID_ICLASS_FACTORY;
    let mut factory: *mut c_void = std::ptr::null_mut();
    let answer: HResult = unsafe {
        // SAFETY: the documented signature of `DllGetClassObject`.
        let call: unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> HResult =
            std::mem::transmute(get_class_object);
        call(
            std::ptr::addr_of!(clsid),
            std::ptr::addr_of!(class_factory),
            &mut factory,
        )
    };
    assert_eq!(
        answer,
        HResult::OK,
        "DllGetClassObject refused our own CLSID"
    );
    assert!(!factory.is_null());

    let factory_vtable = unsafe {
        // SAFETY: `factory` is a COM object, whose first word points at its vtable.
        &**(factory as *const *const FactoryVtbl)
    };
    let mut driver: *mut c_void = std::ptr::null_mut();
    let answer = unsafe {
        // SAFETY: `factory` is live, `outer` is null because nothing aggregates this object,
        // and the out-parameter is writable.
        (factory_vtable.create_instance)(
            factory,
            std::ptr::null_mut(),
            std::ptr::addr_of!(clsid),
            &mut driver,
        )
    };
    assert_eq!(
        answer,
        HResult::OK,
        "the class factory refused to make a driver"
    );
    assert!(!driver.is_null());
    unsafe {
        // SAFETY: the reference `DllGetClassObject` gave this frame. The driver object holds
        // its own and does not depend on the factory staying referenced — it is a `static`.
        (factory_vtable.release)(factory);
    }
    let vtable = unsafe {
        // SAFETY: `driver` is a live COM object.
        &**(driver as *const *const DriverVtbl)
    };
    (
        library,
        Object {
            this: driver,
            vtable: vtable as *const DriverVtbl,
        },
    )
}

#[test]
#[ignore = "needs `cargo build -p nice-azo` first"]
fn the_dll_exports_every_entry_point_a_loader_asks_for() {
    let library = load();
    for name in [
        "DllGetClassObject",
        "DllCanUnloadNow",
        "DllRegisterServer",
        "DllUnregisterServer",
        "ASIODriverMain",
    ] {
        assert!(
            export(library.0, name).is_some(),
            "{name} is not exported: a host finds this DLL by exactly these names"
        );
    }
}

#[test]
#[ignore = "needs `cargo build -p nice-azo` first"]
fn a_host_reading_the_device_gets_the_answers_this_one_advertises() {
    let (_library, object) = create();
    let vtable = unsafe {
        // SAFETY: live for as long as `object` holds its reference.
        &*object.vtable
    };

    // `init`, with a system reference this driver stores and never dereferences.
    assert_eq!(
        unsafe {
            // SAFETY: `this` is the object.
            (vtable.init)(object.this, 0x1234 as *mut c_void)
        },
        Bool::TRUE
    );

    let mut name = [0u8; 32];
    unsafe {
        // SAFETY: the 32-byte buffer `getDriverName` documents.
        (vtable.get_driver_name)(object.this, name.as_mut_ptr())
    };
    assert_eq!(text(&name), "Nice Azo");

    let mut inputs = 0;
    let mut outputs = 0;
    assert_eq!(
        unsafe {
            // SAFETY: two writable `long`s.
            (vtable.get_channels)(object.this, &mut inputs, &mut outputs)
        },
        ResultCode::OK
    );
    assert_eq!((inputs, outputs), (2, 2));

    let (mut min, mut max, mut preferred, mut granularity) = (0, 0, 0, 0);
    assert_eq!(
        unsafe {
            // SAFETY: four writable `long`s.
            (vtable.get_buffer_size)(
                object.this,
                &mut min,
                &mut max,
                &mut preferred,
                &mut granularity,
            )
        },
        ResultCode::OK
    );
    assert_eq!((min, max, preferred, granularity), (32, 256, 64, 1));

    for hertz in [44100.0, 48000.0, 96000.0] {
        assert_eq!(
            unsafe {
                // SAFETY: `canSampleRate` takes a double.
                (vtable.can_sample_rate)(object.this, hertz)
            },
            ResultCode::OK,
            "{hertz} is on the panel"
        );
    }
    assert_eq!(
        unsafe {
            // SAFETY: as above.
            (vtable.can_sample_rate)(object.this, 176_400.0)
        },
        ResultCode::NO_CLOCK
    );

    // The slot whose answer is silently wrong if the declaration is one method out of place:
    // a latency is the number a DAW spends its whole delay compensation on.
    let (mut in_latency, mut out_latency) = (0, 0);
    assert_eq!(
        unsafe {
            // SAFETY: two writable `long`s.
            (vtable.get_latencies)(object.this, &mut in_latency, &mut out_latency)
        },
        ResultCode::OK
    );
    assert_eq!(
        (in_latency, out_latency),
        (128, 128),
        "the preferred 64 frames, plus the bridge, in both directions"
    );

    let mut info = ChannelInfo {
        channel: 1,
        is_input: Bool::TRUE,
        ..Default::default()
    };
    assert_eq!(
        unsafe {
            // SAFETY: the host-owned `ASIOChannelInfo` the slot reads and answers.
            (vtable.get_channel_info)(object.this, std::ptr::addr_of_mut!(info))
        },
        ResultCode::OK
    );
    assert_eq!(text(&info.name), "Azo In R");
    assert_eq!(info.sample_type, 19, "ASIOSTFloat32LSB");
    assert_eq!(info.is_active, Bool::TRUE);

    let mut clocks = [ClockSource::default(); 4];
    let mut count = 4;
    assert_eq!(
        unsafe {
            // SAFETY: an array of four and its count, passed together.
            (vtable.get_clock_sources)(object.this, clocks.as_mut_ptr(), &mut count)
        },
        ResultCode::OK
    );
    assert_eq!(count, 1, "one clock source, internal");
    assert_eq!(text(&clocks[0].name), "Internal");

    let mut position = Split64::default();
    let mut stamp = Split64::default();
    assert_eq!(
        unsafe {
            // SAFETY: two 64-bit counts, each two words.
            (vtable.get_sample_position)(object.this, &mut position, &mut stamp)
        },
        ResultCode::OK
    );
    assert_eq!(position.get(), 0, "nothing has run yet");
    assert!(stamp.get() > 0, "the stamp is wall-clock nanoseconds");

    assert_eq!(
        unsafe {
            // SAFETY: a "can you" selector ignores the option pointer.
            (vtable.future)(
                object.this,
                niceazo::sys::future::CAN_REPORT_OVERLOAD,
                std::ptr::null_mut(),
            )
        },
        ResultCode::OK
    );

    // The feeding side, across a real module boundary: the driver allocates, the host reads
    // back four addresses, and they have to be four *different* live buffers — ASIO's two
    // halves of two channels, not one block handed out four times, which is a bug a host only
    // discovers as a mono recording.
    let mut infos = [
        BufferInfo {
            is_input: Bool::FALSE,
            channel_num: 0,
            buffers: [std::ptr::null_mut(); 2],
        },
        BufferInfo {
            is_input: Bool::FALSE,
            channel_num: 1,
            buffers: [std::ptr::null_mut(); 2],
        },
    ];
    let host_callbacks = callbacks();
    assert_eq!(
        unsafe {
            // SAFETY: the two buffer infos the host named and the callbacks it owns for the
            // life of the buffers.
            (vtable.create_buffers)(
                object.this,
                infos.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK
    );
    let mut message = [0u8; 124];
    unsafe {
        // SAFETY: the 124-byte buffer `getErrorMessage` documents.
        (vtable.get_error_message)(object.this, message.as_mut_ptr())
    };
    assert!(
        text(&message).is_empty(),
        "a successful call leaves no sentence behind: {:?}",
        text(&message)
    );
    let address = |info: &BufferInfo, half: usize| info.buffers[half] as usize;
    let given = [
        address(&infos[0], 0),
        address(&infos[0], 1),
        address(&infos[1], 0),
        address(&infos[1], 1),
    ];
    assert!(
        given.iter().all(|word| *word != 0),
        "the driver answered with {given:?}"
    );
    let mut distinct = given.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        4,
        "four half-buffers, four addresses: {distinct:?}"
    );

    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing besides `this`.
            (vtable.start)(object.this)
        },
        ResultCode::OK
    );
    // One block is 64 frames at 48 kHz, 1.3 ms: waiting out 12 ms is about nine of them, which
    // is a real clock and no measurable part of the test run. This is the first assertion here
    // that a vtable walk cannot fake — the tick ran on the DLL's thread, called back into this
    // process, and moved the counter this object publishes.
    std::thread::sleep(std::time::Duration::from_millis(12));
    let mut running = Split64::default();
    assert_eq!(
        unsafe {
            // SAFETY: two 64-bit counts, each two words; the stamp is not of interest here.
            (vtable.get_sample_position)(object.this, &mut running, std::ptr::null_mut())
        },
        ResultCode::OK
    );
    assert!(
        running.get() >= 64,
        "the clock published nothing: position {}",
        running.get()
    );
    // The same blocks in the page every other process on the machine maps. This is the
    // assertion that reaches past the object at all: the driver took what this process's
    // `bufferSwitch` was called with and put it where a stranger could read it, which is the
    // whole of what the device is for.
    let bus =
        niceazo::win::section::Section::open_or_create().expect("the section the device uses");
    let seen = niceazo::bus::report(bus.view()).expect("the driver turned the page into a bus");
    assert_eq!(
        seen.producer_pid,
        std::process::id(),
        "this process feeds the bus it was told it feeds"
    );
    assert_eq!(seen.rate, 48_000, "the rate readers resample against");
    assert_eq!(seen.block, 64, "the block size the host asked for");
    assert!(
        seen.blocks >= 5,
        "{} blocks in nine of them: the clock's own count",
        seen.blocks
    );
    assert!(
        seen.age_ms < 50,
        "the heartbeat is {} ms old, so a reader would trust it",
        seen.age_ms
    );
    assert_eq!(
        seen.epoch, 1,
        "one producer, so nobody has to resynchronise"
    );
    drop(bus);
    assert_eq!(
        unsafe {
            // SAFETY: `stop` takes nothing; it joins the clock thread before it returns.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: `disposeBuffers` takes nothing, and is legal whether or not buffers
            // were ever cut.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        [
            address(&infos[0], 0),
            address(&infos[0], 1),
            address(&infos[1], 0),
            address(&infos[1], 1),
        ],
        given,
        "`disposeBuffers` frees the memory and leaves the host's array alone: a host looking at \
         its own buffer list afterwards finds the addresses it was given, not a zero it has to \
         guess about"
    );
    assert_eq!(
        unsafe {
            // SAFETY: a second `disposeBuffers` on an instance with no buffers.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK,
        "a host shutting down carelessly is not doing anything wrong"
    );

    // The path that is not built, refused in words: a host has to be able to tell "this device
    // cannot" from "this device crashed".
    let mut inputs = [BufferInfo {
        is_input: Bool::TRUE,
        channel_num: 0,
        buffers: [std::ptr::null_mut(); 2],
    }];
    assert_eq!(
        unsafe {
            // SAFETY: one buffer info, the count the host passed with it, and its callbacks.
            (vtable.create_buffers)(
                object.this,
                inputs.as_mut_ptr(),
                1,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::NOT_PRESENT
    );
    unsafe {
        // SAFETY: the 124-byte buffer `getErrorMessage` documents.
        (vtable.get_error_message)(object.this, message.as_mut_ptr())
    };
    let said = text(&message);
    assert!(
        said.contains("inputs") && said.contains("nice-azo-ctl"),
        "the refusal reached the host as: {said:?}"
    );
    assert_eq!(
        inputs[0].buffers[0] as usize, 0,
        "a refused `createBuffers` leaves the host's pointers as it found them"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` on an instance whose only `createBuffers` was refused.
            (vtable.start)(object.this)
        },
        ResultCode::NOT_PRESENT,
        "a device that started with no buffers would leave its host waiting for a callback"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `outputReady` takes nothing.
            (vtable.output_ready)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: `controlPanel` takes nothing.
            (vtable.control_panel)(object.this)
        },
        ResultCode::NOT_PRESENT,
        "no dialog, so a host should grey the button out"
    );
}

#[test]
#[ignore = "needs `cargo build -p nice-azo` first"]
fn the_reference_count_and_the_refused_query_are_exactly_what_com_promises() {
    // The reference count is the one thing about a COM object a host cannot work around, and a
    // count that reaches zero one call too early is invisible until it is an access violation
    // in somebody's sequencer. So it is read here, through the vtable, on a real object.
    let (library, object) = create();
    let vtable = unsafe {
        // SAFETY: live while `object` holds its reference.
        &*object.vtable
    };

    // While an object is alive the server says "no, you may not unload" — and says it as
    // `S_FALSE`, which is success with the answer no inside it.
    let unload = export(library.0, "DllCanUnloadNow").expect("checked by the other test");
    let answer: HResult = unsafe {
        // SAFETY: the documented signature of `DllCanUnloadNow`.
        let call: extern "system" fn() -> HResult = std::mem::transmute(unload);
        call()
    };
    assert_eq!(answer, HResult::S_FALSE);

    assert_eq!(
        unsafe {
            // SAFETY: `addRef` takes nothing but `this`.
            (vtable.add_ref)(object.this)
        },
        2,
        "the factory handed one reference and this added a second"
    );
    assert_eq!(
        unsafe {
            // SAFETY: the matching `release`.
            (vtable.release)(object.this)
        },
        1,
        "back to the one the host holds"
    );

    let clsid = CLSID_NICE_AZO;
    let foreign = Guid::from_u128(0x0000_0000_0000_0000_c000_0000_0000_0040);
    let mut refused: *mut c_void = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            // SAFETY: `foreign` is a live GUID and `refused` is writable.
            (vtable.query_interface)(object.this, std::ptr::addr_of!(foreign), &mut refused)
        },
        HResult::NO_INTERFACE
    );
    assert!(
        refused.is_null(),
        "COM's rule: a refused query nulls the out-parameter rather than leaving a host to \
         call through whatever was in it"
    );

    // And the query ASIO actually makes: its own class id, used as an interface id.
    let mut again: *mut c_void = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            // SAFETY: as above.
            (vtable.query_interface)(object.this, std::ptr::addr_of!(clsid), &mut again)
        },
        HResult::OK
    );
    assert_eq!(
        again, object.this,
        "one object, whatever name it was asked for by"
    );
    assert_eq!(
        unsafe {
            // SAFETY: the reference that query just added.
            (vtable.release)(object.this)
        },
        1
    );
}

/// A fixed ASIO char buffer, read back as text.
fn text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}
