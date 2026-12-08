//! The render backend: the winit window, the wgpu device, and the frame
//! pipeline that turns a frame's draw list into scissored draw calls.
//!
//! Everything here is internal to the crate; the public API (`Canvas`,
//! `Context`, `Process`, [`run`](crate::run)) lives in the crate root. The
//! one exception is [`embed`], the guest path, re-exported at the root as
//! [`crate::embedded`] because a host reaches it by name.
//! Each frame the backend runs the user's [`Process`] through a
//! [`Context`], updates the scene tree, draws it into a fresh draw list,
//! expands text into glyph quads, sorts the frame's [`Draw`]ings by z, and
//! renders them one scissored draw call at a time to the window's surface.

mod app;
mod bloom;
/// The present desk: the thread that owns one swap chain. The thread is
/// the design, not an implementation detail — and the web target has no
/// threads, so the desk module does not compile there at all. Its
/// frame-side seams compile against `desk_web.rs`, the stub that says
/// plainly that no desk exists on the web.
#[cfg(not(target_arch = "wasm32"))]
mod desk;
#[cfg(target_arch = "wasm32")]
#[path = "desk_web.rs"]
mod desk;
pub(crate) use app::*;

mod copy;

/// Phase-by-phase frame timing, off unless `FROST_PROFILE` names a file.
mod profile;

/// The guest path: frost driven on a surface someone else made.
pub mod embed;

mod frame;
pub(crate) use frame::*;

/// The size pump: Windows border drags draw the size they are about to
/// show, inside the message that proposes it. See the module doc.
mod size_pump;

mod windowing;

/// Native Wayland drop receiving, because winit 0.30's `DroppedFile` is
/// X11-only. Linux-gated; see the module doc for the revisit plan.
#[cfg(target_os = "linux")]
mod wayland_drop;
#[cfg(target_os = "linux")]
pub(crate) use wayland_drop::*;

#[cfg(target_arch = "wasm32")]
mod wasm;
#[cfg(target_arch = "wasm32")]
pub(crate) use wasm::*;

#[cfg(test)]
mod tests;
