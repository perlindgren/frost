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
//! And it needs the bus to itself, which is the part that is about the machine rather than the
//! build. The feeding half of the big test below claims the producer's lease, and a lease is only
//! taken from a producer that stopped beating: with `nice-rack` running, `nice-azo-ctl status`
//! says `producer 35508 · … · 0 ms ago`, and this test's `createBuffers` is answered with a
//! refusal because the honest answer to two producers is that one of them cannot start. That is
//! not a bug to test around — a device that let the test claim the bus would be a device that
//! steals the rack's feed mid-song. Check with `nice-azo-ctl status` and stop whatever is feeding
//! it, or read the refusal as the proof it is.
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
        (256, 128),
        "the preferred 64 frames plus the bridge on the way out, and on the way in the bridge \
         again because the resampler will not start on less than a cushion"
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

    // The other direction — a host that named inputs, on a bus somebody else is feeding — is its
    // own test below. By this line this instance has given the page back: `disposeBuffers` drops
    // the mapping, this is the only process holding it, and what a new instance opens is a page
    // with no header in it. A reader arriving here would be reading an idle machine, which is
    // worth saying and is said by `a_reader_and_a_feeder_in_one_process_meet_in_the_page` and by
    // `a_host_reading_the_inputs_follows_whatever_the_bus_is_carrying` — and the first version of
    // this leg asserted a reader row here, which is how I found out that the page goes away with
    // the last instance holding it.
    //
    // The direction the device refuses, in words: a host has to be able to tell "this device
    // cannot" from "this device crashed", and both lists in one `createBuffers` is the request
    // this one will not guess an answer to.
    let mut both = [
        BufferInfo {
            is_input: Bool::TRUE,
            channel_num: 0,
            buffers: [std::ptr::null_mut(); 2],
        },
        BufferInfo {
            is_input: Bool::FALSE,
            channel_num: 0,
            buffers: [std::ptr::null_mut(); 2],
        },
    ];
    assert_eq!(
        unsafe {
            // SAFETY: two buffer infos, the count the host passed with them, and its callbacks.
            (vtable.create_buffers)(
                object.this,
                both.as_mut_ptr(),
                2,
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
        said.contains("inputs") && said.contains("outputs"),
        "the refusal has to say what to name instead, and reached the host as: {said:?}"
    );
    assert_eq!(
        [both[0].buffers[0] as usize, both[1].buffers[0] as usize],
        [0, 0],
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
#[ignore = "needs `cargo build -p nice-azo` first, and a bus nobody else is feeding"]
fn a_reader_and_a_feeder_in_one_process_meet_in_the_page() {
    // Two instances of one DLL: one feeding, one listening, meeting only in the mapping. That is
    // the arrangement the device exists for with the second process removed — two clocks, two
    // block sizes, one producer's lease and one reader's slot — and the thing it proves that no
    // other test can: the DLL's two directions run at the same time in one address space and find
    // each other through the page rather than through a static. The samples themselves are
    // measured by `tests/receive.rs`; what is asserted here is the meeting.
    //
    // Ignored for the same reason as the big test above: the feeding instance has to win the
    // producer's lease, and it will not take it from a rack that is beating.
    let (_feeder_library, feeder) = create();
    let feed = unsafe {
        // SAFETY: live while `feeder` holds its reference.
        &*feeder.vtable
    };
    assert_eq!(
        unsafe {
            // SAFETY: `this` is the object.
            (feed.init)(feeder.this, 0x1234 as *mut c_void)
        },
        Bool::TRUE
    );
    let out_callbacks = callbacks();
    let mut outs = [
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
    assert_eq!(
        unsafe {
            // SAFETY: two infos, the count, and a `Callbacks` that outlives the instance because
            // `stop` below joins the clock before this frame ends.
            (feed.create_buffers)(
                feeder.this,
                outs.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(out_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "the feeding side has to be able to start before the listening one does"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing.
            (feed.start)(feeder.this)
        },
        ResultCode::OK
    );

    let (_reader_library, reader) = create();
    let read = unsafe {
        // SAFETY: live while `reader` holds its reference.
        &*reader.vtable
    };
    assert_eq!(
        unsafe {
            // SAFETY: `this` is the object.
            (read.init)(reader.this, 0x1234 as *mut c_void)
        },
        Bool::TRUE
    );
    let in_callbacks = callbacks();
    let mut ins = [
        BufferInfo {
            is_input: Bool::TRUE,
            channel_num: 0,
            buffers: [std::ptr::null_mut(); 2],
        },
        BufferInfo {
            is_input: Bool::TRUE,
            channel_num: 1,
            buffers: [std::ptr::null_mut(); 2],
        },
    ];
    let answer = unsafe {
        // SAFETY: as the call above, with the same lifetimes.
        (read.create_buffers)(
            reader.this,
            ins.as_mut_ptr(),
            2,
            128,
            std::ptr::addr_of!(in_callbacks).cast_mut(),
        )
    };
    if answer != ResultCode::OK {
        let mut message = [0u8; 124];
        unsafe {
            // SAFETY: the 124-byte buffer `getErrorMessage` documents.
            (read.get_error_message)(reader.this, message.as_mut_ptr())
        };
        panic!(
            "a host that named inputs was answered {answer:?}: {}",
            text(&message)
        );
    }
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing.
            (read.start)(reader.this)
        },
        ResultCode::OK
    );

    // Sixty milliseconds: about a dozen of the feeder's 64-frame blocks and ten of the reader's
    // 128-frame ones, and enough of both that a cursor that never moved is not luck.
    std::thread::sleep(std::time::Duration::from_millis(60));
    let mut fed = Split64::default();
    let mut heard = Split64::default();
    assert_eq!(
        unsafe {
            // SAFETY: two 64-bit counts each; the time stamps are not read.
            (feed.get_sample_position)(feeder.this, &mut fed, std::ptr::null_mut())
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: as above, on the reader's own count.
            (read.get_sample_position)(reader.this, &mut heard, std::ptr::null_mut())
        },
        ResultCode::OK
    );
    assert!(fed.get() >= 64 * 10, "the feeder delivered {}", fed.get());
    assert!(
        heard.get() >= 128 * 5,
        "the reader delivered {}",
        heard.get()
    );

    let section =
        niceazo::win::section::Section::open_or_create().expect("the page both instances map");
    let seen = niceazo::bus::report(section.view()).expect("the page the feeder claimed");
    drop(section);
    println!(
        "meeting: producer {} at {} Hz, block {}, {} blocks, level {:?}, readers {:?}",
        seen.producer_pid, seen.rate, seen.block, seen.blocks, seen.level, seen.readers
    );
    assert_eq!(seen.producer_pid, std::process::id());
    assert_eq!(
        seen.rate, 48_000,
        "the feeder's rate, which the reader resamples from"
    );
    assert_eq!(seen.block, 64, "and the feeder's block, not the reader's");
    assert!(seen.blocks >= 10, "{} blocks", seen.blocks);
    assert_eq!(
        seen.level,
        [0.0, 0.0],
        "nobody wrote the feeder's halves, so the meter should read the zeros that are there"
    );
    // Both of these are *readings*, and the first run of this test measured 3 overloads out of 45
    // blocks and 64 silent frames. Neither is a bug and neither is an invariant: the feeder's clock
    // is on a 1.3 ms period inside a process that is also running a resampler and this test, and a
    // Windows timer that late is a fact about the machine, which is exactly why the number is in
    // the page for `watch` to print rather than being something a caller can see. The reader's
    // silence is the starting cushion — `Monitor` will not deliver on less than two of its own
    // blocks in the queue — and it cannot be told apart from real silence here anyway, because
    // nobody wrote the feeder's halves. So: bounded, printed, and explained, not equal to zero.
    assert!(
        seen.overloads < seen.blocks,
        "{} late out of {} blocks is a feed that is not arriving at all",
        seen.overloads,
        seen.blocks
    );
    let rows = &seen.readers;
    assert_eq!(rows.len(), 1, "one process reading, so one row: {rows:?}");
    let &(_pid, consumed, slips, silent) = rows.first().expect("checked above");
    assert!(
        consumed > 0,
        "the reader attached but read nothing: {:?}",
        rows.first()
    );
    assert_eq!(
        slips, 0,
        "one producer the whole time, so nothing to resynchronise"
    );
    assert!(
        silent <= 4 * 128,
        "{silent} silent frames is more than the two blocks of cushion a 128-frame host starts on"
    );

    for (name, vtable, this) in [("reader", read, reader.this), ("feeder", feed, feeder.this)] {
        assert_eq!(
            unsafe {
                // SAFETY: `stop` joins the clock thread before it returns, which is what makes
                // the `Callbacks` above safe to stop owning here.
                (vtable.stop)(this)
            },
            ResultCode::OK,
            "{name} would not stop"
        );
        assert_eq!(
            unsafe {
                // SAFETY: `dispose_buffers` takes nothing.
                (vtable.dispose_buffers)(this)
            },
            ResultCode::OK,
            "{name} would not let go of its buffers"
        );
    }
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

/// The consumer's side of the real arrangement: this process reads a bus another program is
/// publishing into.
///
/// The one DLL leg that does not need the machine to itself, because a reader claims no lease —
/// it takes one of the page's reader slots, which is what lets a second program listen to the
/// first one's audio without asking it for anything. Run it while the rack is live and the
/// producer named in the page is a pid this address space cannot touch: that is the
/// cross-process fact, and no in-process test can make it.
///
/// It branches on what the bus is doing rather than insisting on one state, because the two
/// states are both ordinary and each has its own honest answer: a live producer means frames
/// arrive and the producer's own count keeps climbing while we read it; no producer means
/// silence, and a refusal would be a device that cannot be selected before the rack is running.
/// Which branch ran is printed.
///
/// Which branch ran is printed rather than assumed. Both have been, on the machine this device is
/// for, on 2026-12-28, against a `niceazo.dll` built from this source:
///
/// * **live** — `nice-rack` pid 7940 publishing 48 000 Hz at 64 frames, this process a second one
///   holding inputs: 1 664 frames read in 35 ms (128 of them every 2.7 ms, which is the host's own
///   block rate), `slips 0`, at most 256 silent frames for the cold start, and 0 to 128 frames —
///   up to 2.7 ms — between the rack's newest frame and this host's, against the 10.67 ms
///   `getLatencies` answers. Forty runs in a row on the final build: forty passes, no failures, and
///   `nice-azo-ctl watch` printing rows like `reader 38916: 723008 frames, 192 behind (4.0 ms),
///   0 slips, 192 silent` while they ran.
/// * **idle** — the same test with the rack stopped: `createBuffers` and `start` both `OK`, 128
///   frames a block delivered, the halves still the zeros they were cut as, and the page still
///   saying nobody has written a header.
#[test]
#[ignore = "needs `cargo build -p nice-azo` first"]
fn a_host_reading_the_inputs_follows_whatever_the_bus_is_carrying() {
    let (_library, object) = create();
    let vtable = unsafe {
        // SAFETY: live while `object` holds its reference.
        &*object.vtable
    };
    assert_eq!(
        unsafe {
            // SAFETY: `this` is the object; the handle is stored and never dereferenced.
            (vtable.init)(object.this, 0x1234 as *mut c_void)
        },
        Bool::TRUE
    );

    // The page as it is before this test touches it.
    let before = niceazo::win::section::Section::open_or_create()
        .map(|section| niceazo::bus::report(section.view()))
        .expect("a section any process may open");

    let host_callbacks = callbacks();
    let mut infos = [
        BufferInfo {
            is_input: Bool::TRUE,
            channel_num: 0,
            buffers: [std::ptr::null_mut(); 2],
        },
        BufferInfo {
            is_input: Bool::TRUE,
            channel_num: 1,
            buffers: [std::ptr::null_mut(); 2],
        },
    ];
    let mut message = [0u8; 124];
    let answer = unsafe {
        // SAFETY: two buffer infos and the count passed with them, and a `Callbacks` that
        // outlives the instance because `stop` below joins the clock before this frame ends.
        (vtable.create_buffers)(
            object.this,
            infos.as_mut_ptr(),
            2,
            128,
            std::ptr::addr_of!(host_callbacks).cast_mut(),
        )
    };
    let halves = [
        infos[0].buffers[0] as usize,
        infos[0].buffers[1] as usize,
        infos[1].buffers[0] as usize,
        infos[1].buffers[1] as usize,
    ];
    if answer != ResultCode::OK {
        unsafe {
            // SAFETY: the 124-byte buffer `getErrorMessage` documents.
            (vtable.get_error_message)(object.this, message.as_mut_ptr())
        };
        panic!(
            "a host that names inputs was answered {answer:?} ({})",
            text(&message)
        );
    }
    assert!(
        halves.iter().all(|word| *word != 0)
            && halves[0] != halves[1]
            && halves[2] != halves[3]
            && halves[0] != halves[2],
        "an input half is a buffer of its own: {halves:x?}"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing; the buffers above belong to the instance.
            (vtable.start)(object.this)
        },
        ResultCode::OK,
        "a device a host cannot start is a device that cannot be selected"
    );
    // 128 frames at 48 kHz is 2.7 ms, so this is about a dozen of the host's own blocks.
    std::thread::sleep(std::time::Duration::from_millis(35));
    let mut position = Split64::default();
    assert_eq!(
        unsafe {
            // SAFETY: two 64-bit counts, each two words; the stamp is not read here.
            (vtable.get_sample_position)(object.this, &mut position, std::ptr::null_mut())
        },
        ResultCode::OK
    );
    assert!(
        position.get() >= 128,
        "a reader's clock delivered nothing: position {}",
        position.get()
    );

    let section = niceazo::win::section::Section::open_or_create().expect("the mapped page");
    // Not an `expect`: a page that nobody has claimed yet has no header to report, and *that* is
    // the state this device is in when somebody selects it in a settings panel. A test that could
    // only read a claimed page would be a test that cannot describe an idle machine.
    //
    // Two looks 35 ms apart, because the page's reader table reports an *absolute* cursor: the
    // only thing it can be asked is how far it moved between them.
    let first = niceazo::bus::report(section.view());
    std::thread::sleep(std::time::Duration::from_millis(35));
    let after = niceazo::bus::report(section.view());
    // The last thing this instance wrote, read back before it is stopped: what a host would be
    // hearing, half by half, for as long as the clock was running.
    let heard = [
        unsafe {
            // SAFETY: the address `createBuffers` wrote into this host's own `ASIOBufferInfo`,
            // for the 128 frames the same call was told to cut, and the clock has been joined by
            // nothing yet — `stop` is below, and it is `stop` that ends the writes.
            std::slice::from_raw_parts(halves[0] as *const f32, 128)
        }
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs())),
        unsafe {
            // SAFETY: as above, the second channel's half.
            std::slice::from_raw_parts(halves[2] as *const f32, 128)
        }
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs())),
    ];
    drop(section);
    let feeding = before.as_ref().ok().is_some_and(|seen| {
        seen.producer_pid != 0 && seen.producer_pid != std::process::id() && seen.age_ms < 750
    });
    if feeding {
        let seen = before.as_ref().expect("checked above");
        let first = first.expect("a page with a live producer has a header to read");
        let after = after.expect("as above, 35 ms later");
        let mine = |report: &niceazo::bus::Report| {
            report
                .readers
                .iter()
                .find(|(pid, ..)| *pid == std::process::id())
                .map(|&(_, frames, slips, silent)| (frames, slips, silent))
        };
        let (begin, _, _) = mine(&first).expect(
            "a reader on a live bus claims one of the page's slots, so the page should name it",
        );
        let (end, slips, silent) = mine(&after).expect("and still hold it 35 ms later");
        let moved = end - begin;
        println!(
            "live: producer {} at {} Hz, {} → {} blocks; this process read {moved} frames in the \
             last 35 ms (cursor {begin} → {end}), slips {slips}, silent {silent}, peaks {heard:?}",
            seen.producer_pid, seen.rate, seen.blocks, after.blocks,
        );
        assert_eq!(
            after.producer_pid, seen.producer_pid,
            "the producer a second process is reading should not have changed because of it"
        );
        assert!(
            after.blocks > seen.blocks,
            "{} blocks before the reader, {} after: the feed stopped while we were looking at it",
            seen.blocks,
            after.blocks
        );
        assert_eq!(
            after.rate, 48_000,
            "the rack's own rate, which is what the reader resamples against"
        );
        // 35 ms of this host's own clock is 1 680 frames, and a block is 128 of them. The bounds
        // are one block either side of that: enough to tell "served at the clock's rate" from
        // "drained once", "never served", or "served twice over".
        assert!(
            (1_552..=1_808).contains(&moved),
            "{moved} frames in 35 ms is not 128 frames every 2.7 ms"
        );
        assert_eq!(
            slips, 0,
            "one producer throughout, so nothing to resynchronise"
        );
        // The cold start: the first read at a bus that has been running since before this host
        // existed cannot be given the frames it did not exist for, so it is given silence — and
        // live frames from the next block on. Measured on the machine this device is for, forty
        // runs against a live rack: 0 to 256 frames of it, which is the ask that straddles the
        // resync plus one block, and never a running total.
        assert!(
            silent <= 320,
            "{silent} silent frames is more than one cold start plus a block of leeway"
        );
        // And the delay this host is actually living with, which is the number `getLatencies`
        // promises four blocks of. `written` is the newest frame the rack published and `end` the
        // newest this host has taken, both read out of the same page: the gap between them is what
        // sits between the two clocks at this instant. Before the resync was fixed this read 16 384
        // frames — half a ring, 341 ms — and it would have read that forever, because arriving at
        // half a ring behind means staying half a ring behind.
        let lag = after.written.saturating_sub(end);
        println!(
            "live: {lag} frames between the rack's newest frame and this host's, which is \
             {:.2} ms of the {:.2} ms `getLatencies` answers",
            lag as f64 * 1_000.0 / 48_000.0,
            f64::from(4 * 128) * 1_000.0 / 48_000.0,
        );
        assert!(
            lag < 2_000,
            "{lag} frames is {:.2} ms, against the 10.67 ms this device tells a host about",
            lag as f64 * 1_000.0 / 48_000.0,
        );
        // The content claim, and why it is loose and why it is conditional. The meter in the page
        // is the peak of the producer's *last published* block; the half below is one block of
        // this host's resampled stream, which is a different moment in time — so what is claimed
        // is that the two are the same order of magnitude, which is the difference between the
        // reader carrying the rack's audio and carrying its own zeros. Measured the first time:
        // the rack's meter at −51 dBFS, this host's half peaking at 0.0019, −54.5 dBFS.
        if first.level[0] > 0.0 {
            assert!(
                heard[0] > first.level[0] / 64.0 && heard[0] < first.level[0] * 64.0,
                "the page says the last block peaked at {} and the host's half peaked at {}",
                niceazo::bus::dbfs(first.level[0]),
                heard[0],
            );
        }
    } else {
        println!(
            "idle: the page says {after:?}; this process was served {} frames and heard peaks \
             {heard:?}",
            position.get(),
        );
        assert_eq!(
            heard,
            [0.0, 0.0],
            "with nothing feeding the bus the halves should still be the zeros `createBuffers` \
             cut them as"
        );
        // The two honest idle answers, and nothing else: the header was never written, or it was
        // written by a producer that has since stopped. Either way this process claimed no slot,
        // because a reader claims one only once it knows the rate to resample *from* — which is
        // a fact only somebody else's header can supply.
        match &after {
            Err(niceazo::bus::Error::NotOurs { magic: 0 }) => {}
            Err(other) => panic!("a headerless page should say nobody wrote it, not {other:?}"),
            Ok(seen) => assert_ne!(
                seen.producer_pid,
                std::process::id(),
                "this process only read the page, and read it stale"
            ),
        }
    }

    assert_eq!(
        unsafe {
            // SAFETY: `stop` joins the clock thread before it returns.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: `dispose_buffers` takes nothing.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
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
