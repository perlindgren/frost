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
        ResultCode::OK,
        "this leg reads the answers the device advertises through a real buffer set, and a host that \
         names the outputs is asking to feed the bus - which needs the producer's lease. On this \
         machine at this moment, {}. Run it with no rack playing.",
        who_is_on_the_bus()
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
    // The request this device used to refuse, and what it answers now: the bus on the host's inputs,
    // its outputs as a discard sink, and `ASE_OK` rather than a sentence about choosing. What the
    // sweep cares about is the shape of that answer — OK, real addresses, a device that then starts
    // and stops cleanly — because whether the *audio* respects the sink is
    // `a_host_naming_both_directions_gets_the_bus_and_a_labelled_sink`'s job, and that leg has to
    // hold a clock open long enough to look at one.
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
        ResultCode::OK,
        "both directions in one call is what OBS asks on every attempt it makes, so this is the \
         answer a whole family of hosts lives or dies by"
    );
    assert!(
        !both[0].buffers[0].is_null() && !both[1].buffers[0].is_null(),
        "an OK that hands back null buffers is worse than a refusal, because the host will write \
         into them"
    );
    let (first_half, sink_half) = (both[0].buffers[0], both[1].buffers[0]);
    assert_ne!(
        first_half, sink_half,
        "the input half and the sink half must not be the same memory"
    );
    unsafe {
        // SAFETY: the 124-byte buffer `getErrorMessage` documents.
        (vtable.get_error_message)(object.this, message.as_mut_ptr())
    };
    let said = text(&message);
    assert!(
        said.is_empty(),
        "a device that answered OK should not leave a refusal for the host to find next: {said:?}"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing besides `this`, and the buffers above are its.
            (vtable.start)(object.this)
        },
        ResultCode::OK,
        "the host that was given buffers for both directions has to be allowed to run them"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `stop` joins the clock thread, then `dispose_buffers` frees the halves.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: as above; this is the ordinary way out of a stream.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: `outputReady` takes nothing.
            (vtable.output_ready)(object.this)
        },
        ResultCode::OK
    );
    // `controlPanel`'s answer is not a constant any more, so the sweep asserts the rule rather than
    // a value: the device answers `ASE_OK` when there is a control panel for a host to start, and
    // `ASE_NotPresent` - which greys the button out - when there is none. There is one when either
    // `nice-azo-panel.exe` sits beside the DLL or `PANEL_ENV` names a command, and the two build
    // directories this leg runs from differ in exactly that, so each of them exercises a different
    // branch: the release directory now has the panel beside the DLL (the OK branch), while a build
    // directory that only ever built the driver has nothing (the refusal branch).
    //
    // The override is set only when it is needed - that is, only when a real panel is present - so
    // that asserting the OK branch here cannot open a window on somebody's desktop. It is a command
    // that does nothing. `pressing_the_control_panel_button_starts_a_process` is the leg that proves
    // a process really is started.
    let sibling = || {
        let mut path = dll()?;
        path = path.parent()?.to_path_buf();
        path.push("nice-azo-panel.exe");
        Some(path)
    };
    let panel_beside_the_dll = sibling().is_some_and(|path| path.is_file());
    if panel_beside_the_dll {
        unsafe {
            // SAFETY: no other thread of this test is reading the environment, and the variable is
            // removed again below so no later leg inherits it.
            std::env::set_var(niceazo::win::object::PANEL_ENV, "cmd.exe /c cd");
        }
    }
    let answer = unsafe {
        // SAFETY: `controlPanel` takes nothing.
        (vtable.control_panel)(object.this)
    };
    if panel_beside_the_dll {
        unsafe {
            // SAFETY: as above.
            std::env::remove_var(niceazo::win::object::PANEL_ENV);
        }
    }
    assert_eq!(
        answer,
        if panel_beside_the_dll {
            ResultCode::OK
        } else {
            ResultCode::NOT_PRESENT
        },
        "the answer must follow the file layout, and the layout this run was made from is {:?}",
        sibling()
    );
}

/// The device's whole restart surface, in the order a host asks for it, with the page as the only
/// witness.
///
/// Three restarts, because a host has three things it calls restart:
///
/// * `stop` then `start` — the transport's own pause and play. The lease is deliberately *not*
///   given up at `stop` (`win::object::stop`), so the second `start` is a re-claim under this same
///   pid: no epoch bump, no reader on the machine has to resynchronise, and the frame count the
///   host is reading with `getSamplePosition` keeps running.
/// * `disposeBuffers` then `createBuffers` then `start` — what moving a setting past Apply does.
///   This one *is* a new generation: the halves are new, the counters are new, and the position
///   starts at zero, which is what the host's own delay report is rebuilt from.
/// * a **second object** opening the device after the first one handed it back — what reopening a
///   stream does inside one process, because a host does not reuse a COM instance, it makes a new
///   one. `nice-rack`'s Apply path is exactly this.
///
/// The leg exists because a driver can pass every one-block test in this file and still be wrong
/// in a live rack: the first `start` claims the lease and the clock runs, and everything after the
/// first `stop` is code nothing but this file has ever reached. It was written after a live rack
/// showed `Audio running` in its title bar and an idle bus, which is the shape of a stream that
/// came back from a restart without its publisher.
#[test]
#[ignore = "needs `cargo build -p nice-azo` first, and a bus nobody else is feeding"]
fn a_host_that_stops_and_starts_the_stream_publishes_again() {
    fn cut() -> [BufferInfo; 2] {
        [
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
        ]
    }
    /// The refusal, in the words the driver chose, so a failure below says what the device said
    /// rather than only that it disagreed.
    fn said(vtable: *const DriverVtbl, this: *mut c_void) -> String {
        let mut bytes = [0u8; 124];
        unsafe {
            // SAFETY: the 124-byte buffer `getErrorMessage` documents, and `this` outlives the call.
            ((&*vtable).get_error_message)(this, bytes.as_mut_ptr())
        };
        text(&bytes)
    }
    /// The page as a stranger sees it: blocks, frames, epoch, heartbeat age. The mapping is open
    /// only for the length of this call on purpose — the section goes away with its last holder,
    /// and a test that kept one open would hide the fact that `disposeBuffers` released it.
    fn page() -> (u64, u64, u32, u64) {
        let bus = niceazo::win::section::Section::open_or_create().expect("the device's section");
        let seen = niceazo::bus::report(bus.view())
            .expect("a header the driver wrote before it started its clock");
        (seen.blocks, seen.written, seen.epoch, seen.age_ms)
    }

    let (_library, object) = create();
    let vtable = unsafe {
        // SAFETY: live for as long as `object` holds its reference.
        &*object.vtable
    };
    unsafe {
        // SAFETY: `this` is the object; the window handle is stored and never dereferenced.
        (vtable.init)(object.this, 0x1234 as *mut c_void)
    };
    let host_callbacks = callbacks();
    let mut infos = cut();
    assert_eq!(
        unsafe {
            // SAFETY: the two buffer infos this host named, and its callbacks, live for as long
            // as the buffers are.
            (vtable.create_buffers)(
                object.this,
                infos.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "{}",
        said(object.vtable, object.this)
    );
    let position = || {
        let mut frames = Split64::default();
        assert_eq!(
            unsafe {
                // SAFETY: one 64-bit count in two words; the stamp is not of interest.
                (vtable.get_sample_position)(object.this, &mut frames, std::ptr::null_mut())
            },
            ResultCode::OK
        );
        frames.get()
    };

    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing besides `this`.
            (vtable.start)(object.this)
        },
        ResultCode::OK
    );
    std::thread::sleep(std::time::Duration::from_millis(40));
    let (blocks, written, epoch, _) = page();
    let first_position = position();
    assert!(
        blocks >= 10 && written >= 640 && epoch == 1,
        "the stream the first `start` began: {blocks} blocks, {written} frames, epoch {epoch}"
    );

    // Pause, and stay paused long enough for the lease to lapse on its own — 900 ms against the
    // 750 ms a reader will wait before it calls a producer gone. This is the state a restart has to
    // come back from, and it is also the state in which another process would be entitled to take
    // the bus, which is why the epoch has to be the *same* number afterwards: the same pid is
    // continuing its own stream, not dispossessing somebody else's.
    assert_eq!(
        unsafe {
            // SAFETY: `stop` takes nothing, and joins the clock thread before it returns.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );
    std::thread::sleep(std::time::Duration::from_millis(900));
    let (paused, _, _, age) = page();
    assert!(
        age > 900,
        "the page says the producer went quiet {age} ms ago, so this pause really did outlast \
         the lease: {paused} blocks"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` on an instance that still owns its buffers.
            (vtable.start)(object.this)
        },
        ResultCode::OK,
        "a host that pressed play again was refused: {}",
        said(object.vtable, object.this)
    );
    std::thread::sleep(std::time::Duration::from_millis(40));
    let (again, again_frames, epoch_after, age) = page();
    assert!(
        again > paused,
        "the clock published {paused} blocks before the pause and {again} after it, so the \
         restart restarted nothing"
    );
    assert!(again_frames > written, "{written} → {again_frames} frames");
    assert_eq!(
        epoch, epoch_after,
        "the same process continuing its own stream must not look like a new producer, because \
         an epoch bump is what makes every reader on the machine throw away a block"
    );
    assert!(
        age < 50,
        "the heartbeat is {age} ms old, so readers trust it again"
    );
    let resumed = position();
    assert!(
        resumed > first_position,
        "the host's own frame count went {first_position} → {resumed} across the pause: a count \
         that restarted would move every host's delay compensation backwards"
    );

    // The second restart: a new generation of buffers, which is what Apply does. The counters are
    // meant to start over here — `disposeBuffers` says so — so this is the one place the position
    // is expected to be zero, and zero *before* `start` is the assertion that says so.
    assert_eq!(
        unsafe {
            // SAFETY: `stop` takes nothing and joins the clock thread before it returns.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: `disposeBuffers` takes nothing.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
    );
    let mut again_buffers = cut();
    assert_eq!(
        unsafe {
            // SAFETY: a fresh pair of buffer infos and the same callbacks, which the host owns for
            // the life of the buffers it just cut.
            (vtable.create_buffers)(
                object.this,
                again_buffers.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "a second `createBuffers` on the same object was refused: {}",
        said(object.vtable, object.this)
    );
    assert_eq!(
        position(),
        0,
        "a new generation of buffers starts at frame zero, which is what the host rebuilds its \
         delay report from"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` after the buffers were cut again.
            (vtable.start)(object.this)
        },
        ResultCode::OK,
        "the device would not start on its own regenerated buffers: {}",
        said(object.vtable, object.this)
    );
    std::thread::sleep(std::time::Duration::from_millis(40));
    let (rebuilt, _, epoch_rebuilt, _) = page();
    assert!(
        rebuilt >= 10,
        "after a dispose/create restart the page holds {} blocks",
        rebuilt
    );
    assert_eq!(epoch_rebuilt, 1, "one producer throughout this leg");

    // The third restart, and the one an Apply really is: this object hands the device back and a
    // new one opens it, in the same process, while the first object is still referenced — the
    // shape `Side::open` makes and `Side::drop` unpicks. A lease left in the page by an instance
    // that has stopped beating is the thing a new instance has to be able to take back from itself.
    assert_eq!(
        unsafe {
            // SAFETY: `stop` then `disposeBuffers`, the order a host closing a stream uses.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: `disposeBuffers` takes nothing.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
    );
    let (_second_library, second) = create();
    let next = unsafe {
        // SAFETY: live while `second` holds its reference.
        &*second.vtable
    };
    unsafe {
        // SAFETY: `this` is the object.
        (next.init)(second.this, 0x1234 as *mut c_void)
    };
    let mut fresh = cut();
    assert_eq!(
        unsafe {
            // SAFETY: two buffer infos the new host named and its callbacks.
            (next.create_buffers)(
                second.this,
                fresh.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "a new instance could not open the device the previous one in this process had just \
         handed back: {}",
        said(second.vtable, second.this)
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing.
            (next.start)(second.this)
        },
        ResultCode::OK,
        "the second instance refused to start: {}",
        said(second.vtable, second.this)
    );
    std::thread::sleep(std::time::Duration::from_millis(40));
    let (by_now, by_now_frames, epoch_now, age) = page();
    assert!(
        by_now >= 10 && by_now_frames >= 640,
        "the second instance published {by_now} blocks / {by_now_frames} frames"
    );
    assert_eq!(
        epoch_now, epoch_rebuilt,
        "the same process reopening the device is not a takeover, so no reader is told to start \
         again: epoch {epoch_rebuilt} → {epoch_now}"
    );
    assert!(age < 50, "and the heartbeat says so: {age} ms old");
    assert_eq!(
        unsafe {
            // SAFETY: closing the stream this instance opened, in ASIO's order.
            (next.stop)(second.this)
        },
        ResultCode::OK
    );
    assert_eq!(
        unsafe {
            // SAFETY: as above; this is what gives the page back.
            (next.dispose_buffers)(second.this)
        },
        ResultCode::OK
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
        "the feeding side has to be able to start before the listening one does, and it could not: \
         on this machine at this moment, {}. This leg stages a bus of its own, so it needs the \
         producer's lease: run it with no rack playing and no other host holding the device. The \
         refusal itself - `INVALID_MODE`, with the holder's pid in `getErrorMessage` - is what the \
         device is supposed to answer here, and `the_role_is_decided_by_what_the_host_asks_for` and \
         `a_host_naming_both_directions_gets_the_bus_and_a_labelled_sink` cover it",
        who_is_on_the_bus()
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
    assert_eq!(
        rows.len(),
        1,
        "one process reading, so one row: {rows:?}. This leg and the driver instance it made are \
         the only readers it stages, so anything else in that list belongs to somebody else on the \
         machine: right now {} ",
        who_is_on_the_bus()
    );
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
///   0 slips, 192 silent` while they ran. That line was reworded the next day to `reader 38916: at
///   frame 723008, …`, because the old form read as a quantity consumed when it is the slot's cursor
///   in the bus's own frame space, and a cursor of 723 008 next to a producer at 723 072 means one
///   block of lag rather than 723 008 frames of anything.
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

/// The sequence the ASIO host inside OBS uses, transcribed, because OBS is the host this device
/// was built for and OBS could not open it.
///
/// `obs-asio.dll` 3.2.1 is a JUCE host: `obs-asio.pdb`, sitting next to it in
/// `C:\Program Files\obs-studio\obs-plugins\64bit`, names `juce::ASIOAudioIODevice::refreshBufferSizes`
/// and `…::getDefaultBufferSize`, and the one sentence OBS logged about this device,
/// `asio-input: Can't create i/o buffers`, is verbatim `juce_ASIO_windows.cpp:603` — the `else` of
/// `if (err == ASE_OK)` around **two** `createBuffers` attempts. So the question this device has to
/// answer is what JUCE passes to `createBuffers`, and its source answers that twice:
///
/// * `createDummyBuffers` (lines 1038-1074, read on 2026-12-28) names `jmin(2, totalNumInputChans)`
///   inputs **and** `jmin(2, totalNumOutputChans)` outputs in one call, then starts and stops the
///   buffers it may not have got and disposes them, ignoring every answer but the geometry;
/// * `resetBuffers` (lines 891-924) names **every** channel the host asked for, inputs first and
///   outputs after, and `open()` disposes once more and creates with that list (lines 486-503).
///
/// This device answers `getChannels` with two inputs *and* two outputs — naming the outputs is how a
/// host feeds the bus — so a host built this way asks for both directions in one `createBuffers`.
/// It does not ask occasionally: pointed at this device, OBS 33.0.3 asked for `in0, in1, out0, out1`
/// on the probe, the stream and the retry, every run (`pid 33400`, 2026-12-28 21:06:49, in
/// `target\tmp\obs-trace.txt`). That request is granted now — the inputs carry the bus, the outputs
/// are a discard sink — because publishing those outputs to the page these inputs read would be an
/// echo, and the rack holds the lease that any other use of them would need. See
/// [`niceazo::driver::Role::ReaderWithSink`].
///
/// The buffer size is not what went wrong with this host, and the transcription is the reason for
/// saying so: `readBufferSizes` (lines 848-889) substitutes the driver's preferred size whenever
/// the size it was handed is off the ladder, so whatever OBS's panel holds ends up as 64 frames.
/// It is the obvious guess; it is wrong.
///
/// So this leg asks the question OBS asks and pins what the device actually gives: `ASE_OK`, four
/// pairs of addresses, and output halves that a running clock leaves exactly as it found them —
/// which is the one measurement that tells a sink apart from a loopback — plus the trace sentence
/// that says so. Then it asks again with inputs only, so both shapes a host arrives with are in one
/// file.
#[test]
#[ignore = "needs `cargo build -p nice-azo` first"]
fn a_host_naming_both_directions_gets_the_bus_and_a_labelled_sink() {
    // The grant is only half a promise; the trace is the part a person debugging OBS can read, so
    // this leg is written against the file the built DLL appends to. Same mechanism, and the same
    // reason for touching the environment, as `what_a_host_asked_for_reaches_the_trace_file`.
    let trace = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("nice-azo-sink-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&trace);
    unsafe {
        // SAFETY: the environment is process-wide and the ignored legs of this file run one at a
        // time; the DLL loaded below reads this same block from inside this process.
        std::env::set_var(niceazo::log::PATH_ENV, &trace);
    }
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

    let (mut inputs, mut outputs) = (0, 0);
    assert_eq!(
        unsafe {
            // SAFETY: two words the driver writes.
            (vtable.get_channels)(object.this, &mut inputs, &mut outputs)
        },
        ResultCode::OK
    );
    assert_eq!((inputs, outputs), (2, 2), "two to hear, two to feed");

    // `refreshBufferSizes`, and so the size JUCE's `open()` will use: the preferred one, which is
    // this device's own answer rather than a number OBS chose.
    let (mut min, mut max, mut preferred, mut granularity) = (0, 0, 0, 0);
    assert_eq!(
        unsafe {
            // SAFETY: four words the driver writes.
            (vtable.get_buffer_size)(
                object.this,
                &mut min,
                &mut max,
                &mut preferred,
                &mut granularity,
            )
        },
        ResultCode::OK,
        "a host that cannot read the ladder cannot open the device at all"
    );
    println!("juce reads the ladder: {min}..{max}, preferred {preferred}, step {granularity}");
    assert!(
        (min..=max).contains(&preferred),
        "the preferred size has to be on the ladder it was read from"
    );

    let host_callbacks = callbacks();
    // `createDummyBuffers`: two inputs then two outputs, the preferred size, and `start`/`stop`
    // around it because a comment in JUCE says Cubase does it at this point.
    let mut both = [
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
    let probe = unsafe {
        // SAFETY: four buffer infos and the count passed with them, and a `Callbacks` that outlives
        // the instance because nothing here starts a clock.
        (vtable.create_buffers)(
            object.this,
            both.as_mut_ptr(),
            4,
            preferred,
            std::ptr::addr_of!(host_callbacks).cast_mut(),
        )
    };
    let mut message = [0u8; 124];
    unsafe {
        // SAFETY: the 124-byte buffer `getErrorMessage` documents.
        (vtable.get_error_message)(object.this, message.as_mut_ptr())
    };
    let said = text(&message);
    println!("obs probe: 2 in and 2 out at {preferred} frames -> {probe:?}");
    assert_eq!(
        probe,
        ResultCode::OK,
        "this is the call OBS makes, in the shape it makes it; the refusal that used to answer it \
         is the sentence OBS logs as `Can't create i/o buffers`"
    );
    assert!(
        said.is_empty(),
        "a device that just said OK has no business leaving a refusal in `getErrorMessage`: {said}"
    );

    // What the host was actually handed: ASIO wants two halves per channel, and the four pairs
    // below are the difference between "OK" as a word and "OK" as buffers a host can write.
    let pairs: Vec<*mut c_void> = both.iter().flat_map(|info| info.buffers).collect();
    assert_eq!(pairs.len(), 8, "two in and two out, two halves each");
    assert!(
        pairs.iter().all(|p| !p.is_null()),
        "{} of the eight buffers came back null after an OK",
        pairs.iter().filter(|p| p.is_null()).count()
    );
    let mut distinct = pairs.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        pairs.len(),
        "every half-buffer must be its own memory, or two channels share a buffer and one host's \
         audio lands in another's"
    );

    // The measurement that says what the grant really is. Fill the output halves the host was given
    // with a pattern, let the clock run, and look again: a loopback would have written bus audio
    // over it (silence here, since nothing is feeding the bus), and a sink leaves every frame alone.
    // Nothing else in this file can tell those two apart, and only one of them is honest.
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing but `this`, and the buffers exist because the call
            // above said OK and wrote them.
            (vtable.start)(object.this)
        },
        ResultCode::OK,
        "a host that was given buffers for both directions must be allowed to start them"
    );
    let sink: Vec<*mut f32> = both[2..]
        .iter()
        .flat_map(|info| info.buffers)
        .map(|half| half.cast::<f32>())
        .collect();
    assert_eq!(sink.len(), 4, "two output channels, two halves each");
    let mark = |number: usize, frame: usize| number as f32 + 0.5 + frame as f32 / 1_000.0;
    for (number, half) in sink.iter().enumerate() {
        unsafe {
            // SAFETY: these are the halves `createBuffers` returned for this instance's output
            // channels, `preferred` frames long; the clock runs on the reading side, and the point
            // of writing them is to find out whether it cares.
            std::slice::from_raw_parts_mut(*half, preferred as usize)
                .iter_mut()
                .enumerate()
                .for_each(|(frame, cell)| *cell = mark(number, frame));
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    let untouched = sink.iter().enumerate().all(|(number, half)| {
        unsafe {
            // SAFETY: the same four halves, the same length, and the clock has not been joined
            // yet — this is deliberately read while it is running.
            std::slice::from_raw_parts(*half, preferred as usize)
                .iter()
                .enumerate()
                .all(|(frame, cell)| *cell == mark(number, frame))
        }
    });
    assert!(
        untouched,
        "the clock wrote into the output halves of a host that named both directions: this device \
         promised a discard sink and delivered a loopback"
    );
    println!(
        "obs grant: the clock ran for 150 ms and left all {} frames of the sink's buffers as the \
         host wrote them",
        sink.len() * preferred as usize
    );
    assert_eq!(
        unsafe {
            // SAFETY: `stop` joins the clock thread before it returns.
            (vtable.stop)(object.this)
        },
        ResultCode::OK
    );

    // Both halves of the promise, in the file a person debugging a host actually opens: the grant
    // with the buffers, and the count of what was thrown away.
    let written = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        written.contains("GO NOWHERE"),
        "the grant is only honest if it is recorded, and the trace is where a host's owner looks: \
         {written}"
    );
    assert!(
        written.contains("the 2 output channels this host was given discarded"),
        "`stop` should say how many channels and how many frames the sink swallowed, in the unit a \
         person counting what they routed would use: {written}"
    );
    println!("obs grant: the trace says\n{written}");
    assert_eq!(
        unsafe {
            // SAFETY: `dispose_buffers` takes nothing.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
    );

    // `open()`'s own two attempts: the size the host asked for, then the preferred one. Both used to
    // fail identically, and the second failure is where OBS's sentence came from.
    for frames in [128, preferred] {
        let attempt = unsafe {
            // SAFETY: as in the probe above.
            (vtable.create_buffers)(
                object.this,
                both.as_mut_ptr(),
                4,
                frames,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        };
        println!("obs open: 2 in and 2 out at {frames} frames -> {attempt:?}");
        assert_eq!(
            attempt,
            ResultCode::OK,
            "the retry is the same call with a size this device accepts, so an answer other than \
             OK here means the grant moved somewhere the retry does not reach"
        );
        assert_eq!(
            unsafe {
                // SAFETY: `dispose_buffers` takes nothing.
                (vtable.dispose_buffers)(object.this)
            },
            ResultCode::OK
        );
    }

    // The same host, naming the channels it will actually read. This is the shape a ReaRoute or a
    // NiceRack source in OBS arrives as and the shape this device is built for: a reader, which
    // claims no lease and so opens beside the rack rather than instead of it.
    let mut only_inputs = [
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
    assert_eq!(
        unsafe {
            // SAFETY: two buffer infos and the count passed with them; the `Callbacks` outlives the
            // instance because `stop` below joins the clock before this frame ends.
            (vtable.create_buffers)(
                object.this,
                only_inputs.as_mut_ptr(),
                2,
                preferred,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "inputs only is the same device, the same size, and no refusal"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing; the halves above belong to the instance.
            (vtable.start)(object.this)
        },
        ResultCode::OK
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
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
    println!(
        "juce shape that opens: 2 input channels at {preferred} frames, start and stop both OK"
    );
}

/// What a host asked for, read back out of a file the DLL wrote while it was refusing.
///
/// This leg exists because the route the request trace was written for did not work. The sentences
/// below went out with `OutputDebugStringW` and, on the build this device was debugged on, reached no
/// monitor in either namespace — see [`niceazo::win::debug`] for the four shapes that were tried. A
/// driver that describes its own refusals into a void is a driver that cannot be debugged, so
/// [`crate::win::trace`] also appends to a file the user names, and this is the leg that proves the
/// file gets the lines from *the built DLL* rather than only from the library it was compiled from.
///
/// It is a host on purpose: the refused shape, then the accepted one, so a channel that recorded only
/// successes would fail here.
#[test]
#[ignore = "needs `cargo build -p nice-azo` first, and a bus nobody else is feeding"]
fn what_a_host_asked_for_reaches_the_trace_file() {
    // Cargo's scratch directory for this package, not `temp_dir()`: see `tests/scratch.rs` for why a
    // leg that writes to the generic temp directory changes colour with the directory it was built
    // into. If the driver cannot write here, `log::line` drops the line silently and the read below
    // says so — that silence is the channel's one concession, and this leg is what turns it into a
    // failure rather than a mystery.
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("nice-azo-trace-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    unsafe {
        // SAFETY: the environment is process-wide, and the ignored legs of this file run one at a
        // time (`--test-threads=1`, which the legs that own the bus already require), so no other
        // thread is reading the environment while it is changed. The DLL loaded below reads this same
        // environment block from inside this process, which is the whole mechanism being tested.
        std::env::set_var(niceazo::log::PATH_ENV, &path);
    }

    let host_callbacks = callbacks();
    let (_library, object) = create();
    let vtable = unsafe {
        // SAFETY: live while `object` holds its reference.
        &*object.vtable
    };
    unsafe {
        // SAFETY: `this` is the object; the window handle is stored and never dereferenced.
        (vtable.init)(object.this, 0x1234 as *mut c_void)
    };

    let mut asked = [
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
    let both_directions = unsafe {
        // SAFETY: four buffer infos with the count passed beside them, and callbacks that outlive the
        // instance because no clock is started before the dispose below.
        (vtable.create_buffers)(
            object.this,
            asked.as_mut_ptr(),
            4,
            64,
            std::ptr::addr_of!(host_callbacks).cast_mut(),
        )
    };
    assert_eq!(
        unsafe {
            // SAFETY: `dispose_buffers` is allowed on buffers that were cut and never started, which
            // is what JUCE does on the way out of its probe.
            (vtable.dispose_buffers)(object.this)
        },
        ResultCode::OK
    );

    let mut inputs = [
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
    let accepted = unsafe {
        // SAFETY: two buffer infos and the count with them; `stop` below joins the clock before the
        // callbacks go away.
        (vtable.create_buffers)(
            object.this,
            inputs.as_mut_ptr(),
            2,
            64,
            std::ptr::addr_of!(host_callbacks).cast_mut(),
        )
    };
    assert_eq!(
        accepted,
        ResultCode::OK,
        "the second half of this leg needs a stream that was really cut"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `stop` joins the clock thread before returning.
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

    let written = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{path:?} was not readable after two `createBuffers` calls with {env} set to it: {e}",
            env = niceazo::log::PATH_ENV
        )
    });
    println!("--- what the driver left in {}", path.display());
    print!("{written}");

    // The four-channel request, in its own words: this is the line that would have answered the OBS
    // question in one screen had the debug route carried it. What the device then *answered* changed
    // (it is granted, see `a_host_naming_both_directions_gets_the_bus_and_a_labelled_sink`), and this
    // assertion is deliberately about the request rather than the answer — a host's demand should be
    // recorded whether or not it was met.
    assert!(
        written.contains("Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1"),
        "what a host asked for has to be in the file exactly as it arrived, before anything here \
         decided what to do about it"
    );
    // And the two-inputs-only host beside it, so the file shows both shapes a host can arrive with
    // rather than only the one that needs the sink.
    assert!(
        written.contains("Nice Azo was asked for 2 buffers at 64 frames: in0, in1")
            && written.contains("Nice Azo cut 2 input channels at 64 frames"),
        "a trace that only records one shape of host cannot show what the other asked for: {written}"
    );
    // Every line carries when and who, because the file is read beside a host's own log and two hosts
    // may be writing to it. The stamp's exact shape is asserted here rather than in `tests/log.rs`
    // because this is the Windows output: `YYYY-MM-DD HH:MM:SS.mmm`, which is the format an OBS log is
    // written in and so the reason the stamp is a local date at all.
    for line in written.lines() {
        let stamp = line
            .split_once("  pid ")
            .unwrap_or_else(|| panic!("a driver line with no stamp and no pid: {line}"))
            .0;
        assert_eq!(
            stamp.len(),
            23,
            "not a local timestamp to the millisecond: {line}"
        );
        let bytes = stamp.as_bytes();
        assert!(
            bytes[4] == b'-' && bytes[7] == b'-' && bytes[10] == b' ' && bytes[19] == b'.',
            "not `YYYY-MM-DD HH:MM:SS.mmm`, so it cannot be lined up with the host's log: {line}"
        );
        assert!(
            line.contains(&format!("pid {:>6}", std::process::id())),
            "this leg's own process should be named on every line: {line}"
        );
    }
    assert_eq!(
        both_directions,
        ResultCode::OK,
        "not what this leg is about, but the lines above are only worth reading if the host that \
         produced them was served rather than refused"
    );

    let _ = std::fs::remove_file(&path);
    unsafe {
        // SAFETY: as above; the channel is closed again so a later leg cannot land lines in a file
        // nobody is reading.
        std::env::remove_var(niceazo::log::PATH_ENV);
    }
}

/// What a host's "Control Panel" button does on this device.
///
/// Both OBS ASIO hosts put that button in the source's properties and neither looks at the
/// answer - upstream's is `asio_device_show_control_panel` calling `ASIO_ControlPanel(dev)`
/// with the result discarded (`asio-device.c:99-105`) - and the plugin installed on this
/// machine has the hint "Make sure your settings in the Device Control Panel for sample rate
/// and buffer are consistent with what you have set in OBS". So the device is being asked, in
/// words, for a panel that sets a rate and a buffer, and the answer cannot be a window in the
/// host's process. It is a process of its own.
///
/// `NICE_AZO_PANEL` is what turns "it launched something" from an assumption into a reading:
/// the leg names a command that creates a directory, and the directory is the evidence.
#[test]
#[ignore = "starts a process, and needs `cargo build -p nice-azo` first"]
fn pressing_the_control_panel_button_starts_a_process() {
    let marker = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("azo-panel-{}", std::process::id()));
    let _ = std::fs::remove_dir(&marker);
    unsafe {
        // SAFETY: one thread at a time, as every ignored leg in this file requires; the DLL
        // reads this same process's environment block from inside it.
        std::env::set_var(
            niceazo::win::object::PANEL_ENV,
            format!("cmd.exe /c md \"{}\"", marker.display()),
        );
    }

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
    let said = unsafe {
        // SAFETY: `this` is the object, and the call takes nothing else.
        (vtable.control_panel)(object.this)
    };
    let mut message = [0u8; 124];
    unsafe {
        // SAFETY: `this` is the object; the buffer is 124 bytes, which is what ASIO's
        // `getErrorMessage` is allowed to fill.
        (vtable.get_error_message)(object.this, message.as_mut_ptr());
    }
    assert_eq!(
        said,
        ResultCode::OK,
        "controlPanel answered: {}",
        text(&message)
    );

    // Half a second of patience, because the thing being waited for is a process start by
    // `cmd.exe` and a leg that failed at 50 ms would only have proved that Windows is busy.
    let appeared = (0..20).any(|_| {
        if marker.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        false
    });
    assert!(
        appeared,
        "controlPanel said OK and nothing was launched: no {} ",
        marker.display()
    );

    let _ = std::fs::remove_dir(&marker);
    unsafe {
        // SAFETY: as above, and the variable goes back so no later leg inherits a command.
        std::env::remove_var(niceazo::win::object::PANEL_ENV);
    }
}

/// The reason a control panel is worth having: two numbers a person chooses become the numbers
/// the next host is offered, with nothing rebuilt and nothing restarted.
///
/// It writes this user's own settings key, which is the only way to test what the driver
/// *reads*, and it restores the machine before it asserts anything - so a failure here cannot
/// leave 96 kHz behind for `a_host_reading_the_device_gets_the_answers_this_one_advertises` to
/// trip over.
#[test]
#[ignore = "writes HKCU\\Software\\Nice Azo (and restores it), needs `cargo build -p nice-azo` first"]
fn what_a_user_chooses_is_what_the_next_host_is_offered() {
    let before = niceazo::settings::Settings::read();
    // A choice that is already in force would prove nothing, so the leg picks the other pair.
    let (want_rate, want_frames) = if before.rate == 96_000 && before.frames == 192 {
        (44_100, 32)
    } else {
        (96_000, 192)
    };
    niceazo::settings::write(want_rate, want_frames).unwrap_or_else(|why| {
        panic!(
            "a valid choice should be accepted. A refusal here is this machine refusing the \
             write rather than the device refusing the number: HKCU\\{} is an ordinary user \
             key, and what decides whether it can be written is the directory this test \
             executable sits in. Measured: these same bytes copied to the repository's parent \
             write both numbers and pass, while a program that loads no driver is refused this \
             key, a second key with no space in its name, and writes to `LOCALAPPDATA`, \
             `APPDATA` and `TEMP` alike, from inside the repository - the working directory \
             makes no difference, and a PowerShell started from the Start bar refuses it too, \
             so the policy is the directory and not the shell. Build the DLL legs with a \
             `--target-dir` outside the repository before believing a refusal here. {why}",
            niceazo::settings::REG_KEY
        )
    });

    let asked = {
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
        let (mut lo, mut hi, mut pref, mut step) = (0, 0, 0, 0);
        let mut rate = 0.0;
        unsafe {
            // SAFETY: `this` is the object and the four words are writable.
            assert_eq!(
                (vtable.get_buffer_size)(object.this, &mut lo, &mut hi, &mut pref, &mut step),
                ResultCode::OK
            );
            // SAFETY: `this` is the object and the double is writable.
            assert_eq!(
                (vtable.get_sample_rate)(object.this, &mut rate),
                ResultCode::OK
            );
        }
        (lo, hi, pref, step, rate)
    };

    let restored = if before.origin == niceazo::settings::Origin::Defaults {
        // Nothing was chosen before, so "as it was" means no key at all.
        niceazo::settings::clear()
    } else {
        niceazo::settings::write(before.rate, before.frames)
    };
    assert!(
        restored.is_ok(),
        "could not restore the settings: {restored:?}"
    );

    let (lo, hi, pref, step, rate) = asked;
    assert_eq!(
        (lo, hi, step),
        (32, 256, 1),
        "a choice moves the preferred size, never the ladder the device answers"
    );
    assert_eq!(
        pref, want_frames as c_long,
        "the preferred size a host is offered"
    );
    assert_eq!(
        rate, want_rate as f64,
        "the rate a host gets when it asks for none"
    );

    let back = niceazo::settings::Settings::read();
    assert_eq!(
        (back.rate, back.frames, back.origin),
        (before.rate, before.frames, before.origin),
        "the machine should be exactly as this leg found it"
    );
}

/// The one reading the panel has that no other leg can show: a producer on the bus, still on it,
/// while something looks.
///
/// Every other leg that starts a stream finishes in milliseconds, which is long enough to assert a
/// block count and far too short for a second process to catch it mid-flight - so the panel's
/// "Right now" panel, the one that answers "is anything actually playing and how late is it", had
/// only ever been seen drawing its empty state. This leg holds the device open and running for
/// `NICE_AZO_HOLD_MS` (twelve seconds unless told otherwise) so that:
///
/// ```text
/// start  this, from one terminal
/// nice-azo-panel.exe --once     from another, while this one is still holding
/// ```
///
/// prints a producer line naming this process id, at the rate and block size below, with a level that
/// is a number rather than `-inf`. That is the pair of facts the panel exists to put next to each
/// other, and until now nothing but a DAW had ever produced them.
#[test]
#[ignore = "holds the device open for seconds, and claims the producer's lease while it does"]
fn a_producer_that_keeps_going_long_enough_to_be_looked_at() {
    let hold = std::env::var("NICE_AZO_HOLD_MS")
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(12_000);
    let output = |channel: i32| BufferInfo {
        is_input: Bool::FALSE,
        channel_num: channel,
        buffers: [std::ptr::null_mut(); 2],
    };
    let mut infos = [output(0), output(1)];

    let (_library, object) = create();
    let vtable = unsafe {
        // SAFETY: live for as long as `object` holds its reference.
        &*object.vtable
    };
    unsafe {
        // SAFETY: `this` is the object; the window handle is stored and never dereferenced.
        (vtable.init)(object.this, 0x1234 as *mut c_void)
    };
    let host_callbacks = callbacks();
    assert_eq!(
        unsafe {
            // SAFETY: the two buffer infos and the callbacks live for as long as the buffers do.
            (vtable.create_buffers)(
                object.this,
                infos.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "this leg exists to be looked at *while* it produces, and producing means holding the \
         producer's lease for the whole of NICE_AZO_HOLD_MS. On this machine at this moment, {}. \
         Stop whatever is feeding the device first, or read the bus while `a_reader_that_keeps_going_\
         long_enough_to_be_looked_at` is the one holding it open.",
        who_is_on_the_bus()
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing besides `this`.
            (vtable.start)(object.this)
        },
        ResultCode::OK
    );

    let position = || {
        let mut frames = Split64::default();
        assert_eq!(
            unsafe {
                // SAFETY: one 64-bit count in two words; the stamp is not of interest.
                (vtable.get_sample_position)(object.this, &mut frames, std::ptr::null_mut())
            },
            ResultCode::OK
        );
        frames.get()
    };
    let started = position();
    println!(
        "holding the device open: pid {}, 64 frames at the offered rate, for {} ms",
        std::process::id(),
        hold
    );
    std::thread::sleep(std::time::Duration::from_millis(hold));
    let ran = position() - started;

    // Read the page while the stream is still up: this is the same reading the panel makes, from a
    // second process, at the moment the panel would be making it.
    let bus = niceazo::win::section::Section::open_or_create().expect("the device's section");
    let seen = niceazo::bus::report(bus.view()).expect("a header the driver wrote");
    assert_eq!(
        seen.producer_pid,
        std::process::id(),
        "the page should name this process as the producer, because it is"
    );
    assert!(
        ran > 0,
        "the clock was asked to run for {hold} ms and moved {ran} frames"
    );
    assert!(
        seen.blocks > 0 && seen.age_ms < 1_000,
        "a producer that is running is a page whose newest block is recent: {:?}",
        (seen.blocks, seen.age_ms)
    );

    unsafe {
        // SAFETY: `stop` takes nothing besides `this`, and the clock is the driver's to stop.
        (vtable.stop)(object.this)
    };
}

/// The same idea as [`a_producer_that_keeps_going_long_enough_to_be_looked_at`], for the other side
/// of the bridge: a reader that holds the device open for seconds so the page can be asked who is
/// reading it while somebody is.
///
/// This one is deliberately not the producer, and that is most of its value. A reader takes a slot,
/// not the lease, so it is the only long-lived shape that can be opened *beside* a rack that is
/// already feeding — which is the arrangement the device exists for, and the one every other leg in
/// this file stages inside a single process. Run it while the rack plays and `nice-azo-ctl watch`
/// shows both rows the page is meant to keep:
///
/// ```text
/// bus     producer  7528 · 48000 Hz · 64 frames · …
///   reader  pid  1234 …
/// ```
#[test]
#[ignore = "holds the device open for seconds as a reader, beside whatever is feeding it"]
fn a_reader_that_keeps_going_long_enough_to_be_looked_at() {
    let hold = std::env::var("NICE_AZO_HOLD_MS")
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(10_000);
    let input = |channel: i32| BufferInfo {
        is_input: Bool::TRUE,
        channel_num: channel,
        buffers: [std::ptr::null_mut(); 2],
    };
    let mut infos = [input(0), input(1)];
    let (_library, object) = create();
    let vtable = unsafe {
        // SAFETY: live for as long as `object` holds its reference.
        &*object.vtable
    };
    unsafe {
        // SAFETY: `this` is the object; the window handle is stored, never dereferenced.
        (vtable.init)(object.this, 0x1234 as *mut c_void)
    };
    let host_callbacks = callbacks();
    assert_eq!(
        unsafe {
            // SAFETY: the two infos and the callbacks outlive the buffers.
            (vtable.create_buffers)(
                object.this,
                infos.as_mut_ptr(),
                2,
                64,
                std::ptr::addr_of!(host_callbacks).cast_mut(),
            )
        },
        ResultCode::OK,
        "a reader names inputs only, which is the shape that must always open — with a rack feeding, \
         with one about to, and with none"
    );
    assert_eq!(
        unsafe {
            // SAFETY: `start` takes nothing besides `this`.
            (vtable.start)(object.this)
        },
        ResultCode::OK
    );
    // The slot appears on the reader's own first clock tick, so the baseline is taken by waiting for
    // it rather than by assuming `start` returned with the thread already fed.
    let cursor = || -> Option<u64> {
        let section = niceazo::win::section::Section::open_or_create().ok()?;
        let seen = niceazo::bus::report(section.view()).ok()?;
        let me = std::process::id();
        seen.readers
            .iter()
            .find(|(pid, ..)| *pid == me)
            .map(|(_, tail, ..)| *tail)
    };
    let mut began = None;
    for _ in 0..50 {
        if let Some(at) = cursor() {
            began = Some(at);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let began = began.expect(
        "a running reader claims a slot on its first block; one second of clock ticks found none, \
         so either the clock never started or the slot it claimed belongs to no pid this process \
         can find in its own page",
    );
    println!(
        "reading the device: pid {}, 64 frames, for {} ms from frame {began} — watch it from \
         another terminal",
        std::process::id(),
        hold
    );
    std::thread::sleep(std::time::Duration::from_millis(hold));

    // The page's own account, while this instance is still reading it.
    let section = niceazo::win::section::Section::open_or_create().expect("the device's section");
    let seen = niceazo::bus::report(section.view()).expect("a header somebody wrote");
    drop(section);
    let me = std::process::id();
    let rows: Vec<String> = seen
        .readers
        .iter()
        .map(|(pid, tail, slips, silent)| {
            format!("pid {pid} at frame {tail} slips {slips} silent {silent}")
        })
        .collect();
    assert!(
        seen.readers.iter().any(|(pid, ..)| *pid == me),
        "a reader that is running has a slot with its pid in it, and the page names {rows:?} \
         while this process ({me}) is reading it"
    );
    let &(_, tail, slips, silent) = seen
        .readers
        .iter()
        .find(|(pid, ..)| *pid == me)
        .expect("checked above");
    assert!(
        tail > began,
        "the slot was claimed and then never advanced: the cursor sat at frame {began} while the bus \
         published to frame {} — the reader attached and read nothing",
        seen.blocks as u64 * seen.block as u64
    );
    // `tail` is a position in the bus's own frame space, not a quantity this instance moved: a host
    // that attached at frame 36 million and kept up for three seconds reports 36 144 000, which is
    // not a thing anyone read. So the number printed is the difference, and the position is printed
    // beside it for `watch` to be compared against.
    println!(
        "advanced {} frames in {} ms as reader {me} — the slot's cursor now sits at frame {tail} \
         against the bus's {} ({} Hz, {} blocks published), {} behind, {} slips, {} silent frames",
        tail - began,
        hold,
        seen.blocks as u64 * seen.block as u64,
        seen.rate,
        seen.blocks,
        seen.blocks as u64 * seen.block as u64 - tail,
        slips,
        silent
    );

    unsafe {
        // SAFETY: `stop` takes nothing besides `this`.
        (vtable.stop)(object.this)
    };
}

/// Who else, if anybody, is on the bus at this instant, in words a failing leg can print.
///
/// Several legs in this file stage a bus of their own: one claims the producer's lease, one asserts
/// that exactly one process is reading. Both hold on an idle machine and both stop holding the moment
/// somebody's rack is playing or a third-party host has the device open — and then the driver refuses,
/// correctly, and the leg fails over a state of the machine rather than over the device. This reads the
/// answer off the page the driver refused over, so the failure names the tenant instead of leaving a
/// `left == right` diff for a person to explain. `Peek` looks at the mapping without making one: a leg
/// that failed because the bus was busy is not a leg that should be adding pages to it.
fn who_is_on_the_bus() -> String {
    let me = std::process::id();
    match niceazo::win::section::Peek::look() {
        Ok(Some(peek)) => match niceazo::bus::report(peek.view()) {
            Ok(seen) => {
                let mut tenants = Vec::new();
                if seen.producer_pid != 0 && seen.producer_pid != me {
                    tenants.push(format!(
                        "a producer, pid {}, {} Hz, its last block {} ms ago",
                        seen.producer_pid, seen.rate, seen.age_ms
                    ));
                }
                for (pid, ..) in &seen.readers {
                    if *pid != 0 && *pid != me {
                        tenants.push(format!("a reader, pid {pid}"));
                    }
                }
                if tenants.is_empty() {
                    "the page is empty apart from this process".to_string()
                } else {
                    tenants.join(" and ")
                }
            }
            Err(error) => format!("there is a page and it is not a bus: {error}"),
        },
        Ok(None) => "there is no page, so nothing is producing".to_string(),
        Err(error) => error,
    }
}

/// A fixed ASIO char buffer, read back as text.
fn text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}
