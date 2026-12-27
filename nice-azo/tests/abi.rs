//! The layouts a host was compiled against.
//!
//! These assertions are the whole reason `sys.rs` can be a hand-written declaration
//! instead of a vendored header. A wrong size here is a wrong `channel_num` in a DAW on a
//! machine that is already playing audio, so the check runs where no DAW is: `size_of` and
//! `align_of` on both sides of a boundary that no compiler can verify for us.

use niceazo::sys::{
    BufferInfo, Callbacks, ChannelInfo, ClockSource, DriverVtbl, Split64, VTABLE_SLOTS,
};

#[cfg(target_pointer_width = "64")]
#[test]
fn the_vtable_is_one_pointer_per_method() {
    // `IUnknown`'s three plus ASIO's 21, and nothing else. `azo-sys` declares the same 21
    // methods in the same order (`azo-sys-0.4.1/src/lib.rs:25-48`) and cwASIO fills a vtable
    // of the same shape, so a count that moves means one of the three is wrong — and the
    // host, not this test, would be the last one to find out.
    assert_eq!(size_of::<DriverVtbl>(), VTABLE_SLOTS * size_of::<usize>());
    assert_eq!(VTABLE_SLOTS, 24);
}

#[test]
fn buffer_info_is_packed_as_the_host_declares_it() {
    // `azo-sys` declares `ASIOBufferInfo` `#[repr(C, packed(4))]` (azo-sys-0.4.1/src/lib.rs:362),
    // which on x86-64 means 4 + 4 + 16 with an alignment of 4 rather than 8.
    assert_eq!(size_of::<BufferInfo>(), 24);
    assert_eq!(align_of::<BufferInfo>(), 4);
}

#[test]
fn callbacks_are_four_pointers_at_packed_alignment() {
    assert_eq!(size_of::<Callbacks>(), 4 * size_of::<usize>());
    assert_eq!(align_of::<Callbacks>(), 4);
}

#[test]
fn channel_info_is_not_packed_and_ends_with_its_name() {
    // 4 × `long` + the sample type + 32 bytes of name.
    assert_eq!(size_of::<ChannelInfo>(), 52);
    assert_eq!(align_of::<ChannelInfo>(), 4);
}

#[test]
fn clock_source_carries_its_name_unpacked() {
    // Three `long`s, the `ASIOBool`, and 32 bytes of name — `azo-sys` declares it plain
    // `#[repr(C)]`, unlike `Callbacks` and `BufferInfo` above it in the same file.
    assert_eq!(size_of::<ClockSource>(), 48);
    assert_eq!(align_of::<ClockSource>(), 4);
}

#[test]
fn a_sixty_four_bit_count_is_two_words_high_first() {
    let position = Split64::new(0x0000_0001_0000_0002);
    assert_eq!(position.hi, 1);
    assert_eq!(position.lo, 2);
    assert_eq!(position.get(), 0x0000_0001_0000_0002);
}

#[test]
fn a_guid_formats_the_way_the_registry_and_azo_both_expect() {
    // `azo` trims braces before parsing (`azo-0.6.1/src/driver.rs:142`), so braces are
    // accepted; upper case is what every vendor's key looks like in `regedit`.
    let text = niceazo::sys::CLSID_NICE_AZO.to_reg_string();
    assert!(text.starts_with('{') && text.ends_with('}'));
    assert_eq!(text.len(), 38);
    assert_eq!(text, "{7A5C1E30-9E4B-4B77-8F3A-2D6C5A1B9C44}");
}
