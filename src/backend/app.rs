use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

#[cfg(not(target_arch = "wasm32"))]
use std::future::Future;
// Ungated since the uniform arena: the bind group layouts the arena needs are
// built on every target, so the type the window sizes carry is no longer a
// native-only import. It was gated when nothing on wasm asked for a binding
// size, and the wasm check — which no cargo hook runs — is how that came back
// to bite (docs/benchmarking.md §1, trap (a)'s cousin).
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
// `block_on`'s machinery, and `block_on` is native-only for the reason on its
// own doc comment; ungated, these three were dead imports on the web target.
#[cfg(not(target_arch = "wasm32"))]
use std::task::{Context as TaskContext, Poll, Waker};

use gilrs::{EventType, Gilrs};
use wgpu::{
    Adapter, AddressMode, BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout,
    BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingResource, BindingType, Buffer,
    BufferBinding, BufferBindingType, BufferDescriptor, BufferUsages, ColorTargetState,
    ColorWrites, CommandEncoderDescriptor, CurrentSurfaceTexture, Device, Extent3d, FilterMode,
    FragmentState, Instance, MipmapFilterMode, MultisampleState, PipelineCompilationOptions,
    PipelineLayout, PipelineLayoutDescriptor, PresentMode, PrimitiveState, Queue,
    RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline, RenderPipelineDescriptor,
    Sampler, SamplerBindingType, SamplerDescriptor, ShaderModule, ShaderModuleDescriptor,
    ShaderSource, ShaderStages, StoreOp, Surface, SurfaceConfiguration, SurfaceTexture,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDescriptor,
    TextureDimension, TextureFormat, TextureSampleType, TextureUsages, TextureView,
    TextureViewDescriptor, TextureViewDimension, VertexState,
};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;

use winit::keyboard::{NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::backend::bloom::Bloom;
use crate::backend::copy::pad_rows;
use crate::backend::desk;
use crate::backend::frame::*;
use crate::backend::profile::{FrameProfile, Phase};
#[cfg(target_arch = "wasm32")]
use crate::backend::wasm::hide_fallback;
use crate::backend::windowing::*;
#[cfg(target_os = "linux")]
use crate::backend::{WaylandDrop, WaylandDropEvent};
use crate::objects::*;
use crate::text;
use crate::{Canvas, Context, KeyCode, Process};

/// The frame's offscreen target: the texture the scene renders into,
/// paired with the pass that carries it to the window (the texture as
/// shader source, the sampler — `Config::blit_filter` — that stretches it,
/// and the letterbox fit uniform), so the stretch is a `set_bind_group` and
/// three vertices. Two reasons for one: fixed render size mode (see
/// `Config::render_size`), where the buffer is smaller or larger than the
/// window, and the float frame buffer ([`Frost::hdr_frames`]), where the
/// window cannot hold what the shaders write. The blit samples the buffer
/// and writes the surface, so neither end re-encodes what the other encoded.
struct BlitTarget {
    /// The size this target was built for; a surface of exactly this size
    /// renders to directly and leaves the target unused.
    size: [u32; 2],
    /// The filter this target's sampler samples with; a runtime change to
    /// the engine's filter (see [`Context::set_blit_filter`]) retires the
    /// cached target, and the next stretched frame builds a fresh sampler.
    ///
    /// [`Context::set_blit_filter`]: crate::Context::set_blit_filter
    filter: SpriteFilter,
    /// The texture behind `view`: nothing reads it after construction (the
    /// view and bind group keep the GPU resource alive on their own), but
    /// holding it makes the target's ownership obvious.
    _texture: wgpu::Texture,
    view: TextureView,
    /// The frame's emissive target, present exactly when the scene pipelines
    /// carry a second output: the same size as `view`, the same float format,
    /// and holding what each surface puts out rather than what the lights
    /// made of it. Nothing reads it yet — bloom will — but it is drawn into
    /// and cleared with every frame, because a target nobody writes is a
    /// second full-res allocation spent for a look that never arrived.
    emissive: Option<(wgpu::Texture, TextureView)>,
    /// The bloom chain: this target's emissive target, blurred once per preset
    /// level, ready for the stretch pass to add back. Dormant — one black
    /// texel and weights of zero — when there is no bloom to do; the present
    /// pass binds the plumbing's full width either way, so this is never absent.
    bloom: Bloom,
    /// The 16-byte letterbox fit (`vec2` + padding), rewritten by `render`
    /// whenever the surface's aspect may have moved.
    /// The format the frame buffer was built in, which is the format every
    /// bloom level is built in too. Stored because a chain woken later has to
    /// match it, and the answer that decides it (`float_target`) depends on the
    /// adapter, not on the frame.
    format: TextureFormat,
    /// The stretch pass's own sampler, kept for the same reason the bind group
    /// is: a chain woken mid-run rebinds it rather than making a second one.
    sampler: Sampler,
    fit_buffer: Buffer,
    bind_group: BindGroup,
}

pub(crate) struct Frost<P: Process> {
    instance: Instance,
    adapter: Adapter,
    device: Device,
    queue: Queue,
    /// The user's vsync request; maps to the surface's presentation mode
    /// (`PresentMode::AutoVsync` / `AutoNoVsync`) when the surface is
    /// (re)configured. `Context::set_vsync` flips it mid-run; the frame
    /// that finds it disagreeing with `surface_vsync` reconfigures the
    /// swap chain (see `apply_vsync_change`).
    vsync: bool,
    /// The vsync state the surface was last configured with; the mirror
    /// that makes a `Context::set_vsync` flip visible exactly once (see
    /// `apply_vsync_change`).
    surface_vsync: bool,
    /// The `Config`'s swap-chain depth (`Config::frame_latency`), applied as
    /// `desired_maximum_frame_latency` wherever frost owns the window. A
    /// guest's chain is the host's business: there the depth is left at
    /// whatever the surface's default config asked for (see
    /// [`Self::chain_latency`]).
    frame_latency: u32,
    /// The `Config`'s initial window inner size in logical pixels, or
    /// `None` for the platform default; used once in `create_window`.
    window_size: Option<[u32; 2]>,
    /// The `Config`'s initial inner size in physical pixels; used once in
    /// `create_window`, and it wins over `window_size` there.
    window_size_px: Option<[u32; 2]>,
    /// The `Config`'s fullscreen request; applied once in `create_window`.
    fullscreen: bool,
    /// The `Config`'s resizability request; applied once in
    /// `attach_window`.
    resizable: bool,
    /// The `Config`'s fixed render size in physical pixels, or `None` to
    /// render at the window's own resolution (see `Config::render_size`).
    render_size: Option<[u32; 2]>,
    /// The filter the stretch pass samples the render buffer with when its
    /// size differs from the surface (see `Config::blit_filter`).
    blit_filter: SpriteFilter,
    /// The glow the app asked for (`Config::bloom`, live through
    /// [`Context::set_bloom`](crate::Context::set_bloom)): a strength, zero
    /// for none. It is read every frame, so turning a glow on or off mid-run is
    /// one assignment; what is not free is asking for a glow on a frame that
    /// was built without a chain, which the render path pays for on that frame.
    bloom: f32,
    /// The headroom the app asked for (`Config::tone_map`, live through
    /// [`Context::set_tone_map`](crate::Context::set_tone_map)): the share of
    /// the display range kept for light above white, zero for none. It reaches
    /// the shader through the stretch pass's own uniform, which is rewritten
    /// every frame, so asking for a different headroom costs nothing and lands
    /// immediately — unlike [`Self::bloom`], which may have to build the chain
    /// that a glow is made of before the number means anything.
    tone_map: f32,
    #[allow(dead_code)]
    window_id: Option<WindowId>,
    /// Native Wayland drop receiver, Linux only: winit 0.30 delivers
    /// `DroppedFile` on X11 alone, so under a Wayland session the drops
    /// this field catches are the whole story. `None` on X11 (the handle
    /// asks for a Wayland display and gets an X11 one) and on any window
    /// made before the compositor globals answered; re-armed with each
    /// attached window because the data device is keyed to the surface
    /// that receives `enter`.
    #[cfg(target_os = "linux")]
    wayland_drop: Option<WaylandDrop>,
    /// The winit window (shared), kept so we can call `request_redraw` for
    /// continuous per-frame rendering.
    window: Option<Arc<Window>>,
    window_occluded: bool,
    logical_size: (u32, u32),
    /// A corrected shape the aspect lock asked for, carried from
    /// the resize event to the frame loop: winit treats a request
    /// made during `Resized` as a geometry restamp with no resize
    /// request (state.rs), which would stamp the corrected fiction
    /// as the window's geometry while the real window stays where
    /// the compositor has it — and the compositor lays title-bar
    /// buttons against geometry. The frame loop asks for ordinary
    /// moves.
    aspect_pending: Option<(u32, u32)>,
    /// The client size seen by the last `Resized` event, physical pixels;
    /// the baseline [`Self::snap_aspect`] measures the drag against.
    /// `(0, 0)` until the first resize lands.
    last_resized_px: (u32, u32),
    scale: f32,
    surface: Option<Surface<'static>>,
    /// The current spell of frames the surface would not hand over: the
    /// reason first seen, and how many frames it has cost.
    ///
    /// A surface that will not answer is ordinary — a fullscreen transition
    /// loses it for seconds at a stretch — and it is worth one line, not one
    /// per frame. Measured: three seconds of a macOS fullscreen exit printed
    /// 9,420 identical lines, which is an hour of log in an afternoon and
    /// buries the handful of lines that actually explain the pause.
    surface_gone: Option<(&'static str, u32)>,
    /// Only an actual Lost result asks an embedded host to replace the surface.
    /// Occlusion and timeouts must retain the surface and its pipelines.
    surface_needs_recreation: bool,
    /// The swap-chain format a host chose when it built its surface, or
    /// `None` for frost's own window, where the engine picks.
    ///
    /// Only [`Self::attach_surface`] records one: a guest's surface comes
    /// from outside, and a swap chain built on a format the host did not
    /// choose would be a surprise handed to whoever composites it.
    surface_format: Option<TextureFormat>,
    /// Whether the surface has a swap chain at all. `false` until a
    /// configure succeeds, and the reason [`Self::acquire_frame`] refuses
    /// to ask a surface for a texture — which wgpu takes as a panic.
    /// Distinct from [`Self::format`], which is also `None` while a
    /// configured chain waits for its pipelines to be rebuilt.
    surface_unconfigured: bool,
    /// The last size the resize line spoke about, so a window told its own
    /// size twice by a chatty compositor does not report that it resized
    /// twice. The work `resize` does is not skipped, only the sentence.
    resize_logged: (u32, u32, u32, u32),
    /// A size the window asked for that the engine has not accepted yet, with
    /// the moment it was asked. See [`Frost::note_resize`].
    resize_pending: PendingResize,
    /// The physical client size the size pump last drew ahead of the
    /// window's own rectangle, for a border drag's
    /// `WM_WINDOWPOSCHANGING` answers (see [`size_pump`]). While it
    /// equals [`Self::pixel_size`], the records are not wrong — they are
    /// the proposal the window is about to become — and the truth check
    /// in [`Self::render`], which reads the rectangle the window still
    /// has, leaves them alone.
    #[cfg(windows)]
    pump_px: Option<(u32, u32)>,
    line_pipeline: Option<RenderPipeline>,
    polyline_pipeline: Option<RenderPipeline>,
    circle_pipeline: Option<RenderPipeline>,
    rect_pipeline: Option<RenderPipeline>,
    shape_pipeline: Option<RenderPipeline>,
    sprite_pipeline: Option<RenderPipeline>,
    /// The same sprite shader blended additively, for the draws whose nodes ask
    /// to add their light instead of covering with it. See
    /// [`ADDITIVE_BLEND`].
    sprite_additive_pipeline: Option<RenderPipeline>,
    /// Pipelines for game-authored programs — the WGSL a game hands to
    /// [`crate::Shape::with_program`] — one per distinct source, compiled
    /// over the sprite pipeline's own bind group layout so the arena
    /// uniform, the texture caches, and both light fields bind exactly as
    /// they do for the engine's sprites. Built at first sight of a source
    /// and dropped whenever the frame's format changes, which is the only
    /// thing any of them was ever built against.
    custom_pipelines: HashMap<Arc<str>, RenderPipeline>,
    /// The sprite pipeline's layout, kept past pipeline creation for the
    /// one reader that outlives setup: the user-program builder, which
    /// must build its pipelines on the very layout the sprite's bind
    /// groups were cut from. Every other pipeline drops its layout as
    /// soon as the pipeline exists.
    sprite_pipeline_layout: Option<PipelineLayout>,
    /// The format and emissive target the scene pipelines were built
    /// against this surface spell, remembered so a program compiled
    /// mid-frame cannot disagree with the pass it draws into.
    frame_format: Option<TextureFormat>,
    frame_emissive: Option<TextureFormat>,
    particle_pipeline: Option<RenderPipeline>,
    /// The tile map pipeline: one instanced quad per tile, sampling the
    /// batch's atlas through per-instance UV bounds.
    tilemap_pipeline: Option<RenderPipeline>,
    /// Stretches the fixed render size buffer over the window (see
    /// `Config::render_size`); unused when the frame renders at the
    /// window's own resolution.
    blit_pipeline: Option<RenderPipeline>,
    /// The frame's offscreen target, built on the first frame that needs
    /// one: absent only when the frame renders at the window's own size
    /// *and* the surface can hold the frame itself.
    blit_target: Option<BlitTarget>,
    /// The index buffer for particle batches: one quad per instance
    /// (`[0, 1, 2, 2, 1, 3]`), created once and shared by every batched
    /// draw in every frame.
    particle_index_buffer: Option<Buffer>,
    /// A 1x1 white placeholder texture and its sampler, bound by every
    /// non-sprite particle batch: the particle pipeline's bind group always
    /// carries a texture (binding 2) and a sampler (binding 3), but the SDF
    /// kinds — circles and rectangles — never sample it.
    particle_placeholder: (TextureView, Sampler),
    /// The two sampling filters, one sampler each, shared by every
    /// cached texture: a tileset shown nearest on a tile map and
    /// bilinear as a sprite uploads ONE texture and picks its sampler
    /// by filter — the samplers depend on nothing else.
    sampler_linear: Sampler,
    sampler_nearest: Sampler,
    /// The frame's light field storage buffer: a 32-byte header plus one
    /// 48-byte record per light at the peak count so far. It starts at
    /// the buffer's minimum size — the header plus one vec4, the WGSL
    /// layout's minimum binding size — because a lightless frame still
    /// binds it (the shaders read the field for the ambient), and it only
    /// ever grows: the WGSL field's tail is an unsized array sized by the
    /// bound buffer, so a bigger buffer simply holds more records, and a
    /// lighter frame writes a shorter slice into the same buffer.
    field_buffer: Buffer,
    /// The frame's occluder field storage buffer: a 16-byte header plus one
    /// 48-byte record per occluder at the peak count so far. Same
    /// grow-only rationale as [`Frost::field_buffer`]; a frame with no
    /// occluders still binds it (the shaders read the field's count), and
    /// the WGSL field's tail is an unsized array sized by the bound buffer.
    occluder_buffer: Buffer,
    /// The GPU resources for each distinct sprite image, keyed by the
    /// `(pointer, generation)` of its pixel-data `Arc`: the pointer alone
    /// is not enough, because a freed buffer's address can be reused for a
    /// different buffer (an atlas repack, a rebuilt in-memory image).
    /// Sprite constructors stamp a new generation on every construction,
    /// and atlases bump theirs on a repack, so a stale texture is never
    /// served for new pixels. Sprites sharing one file share one texture,
    /// so the map stays bounded by the number of distinct images. A
    /// `TextureView` keeps its texture alive, so only the view and the
    /// sampler are stored. When an atlas repacks, its stale entry is
    /// evicted right after the text is expanded; a sprite buffer's stale
    /// entry is evicted lazily, when a new buffer recycles its address.
    sprite_resources: HashMap<(u64, u64), TextureView>,
    /// The frame's uniforms, all of them, in one buffer: every draw that has a
    /// uniform owns a run of it, the frame uploads the whole thing once, and
    /// each draw slides its pipeline's bind group window to its own run with a
    /// dynamic offset.
    ///
    /// This exists because a uniform buffer and a bind group per draw is the
    /// dearest CPU cost a frame pays: measured on an Apple M4 Max in a
    /// release build, 6.9 microseconds a draw against 0.4 with the arena — a
    /// 243-draw frame of glyph quads went from 2.1 ms to 0.3 ms. (A pool of
    /// buffers reused across frames was measured too, and lands in between
    /// at 3.4 microseconds a draw: the per-draw `write_buffer` survives, and
    /// it is half the cost. See the `draw_cost` bench.)
    ///
    /// The buffer is grow-only and reused between frames, so the only work
    /// a frame does here is one `write_buffer` of the bytes it already built.
    /// It never needs to shrink: an idle run is bytes nobody reads.
    uniform_arena: Option<Buffer>,
    /// Byte alignment of an arena run: the device's uniform-offset alignment
    /// (256 on every backend so far), since a dynamic offset must be a
    /// multiple of it. Runs are padded up to this width, not fixed at it — a
    /// polyline's 2080 bytes and a rectangle's 32 sit side by side, each
    /// paying for its own uniform rather than for the largest one.
    arena_stride: u64,
    /// Where each draw's bytes are: one offset per entry of the frame's draw
    /// list, written by the arena walk before the pass and read by the draw
    /// itself. Offsets are data rather than arithmetic repeated on both sides
    /// of the pass because the runs are not one size — only the walk that
    /// packed them can say where a draw landed.
    arena_offsets: Vec<u32>,
    /// The sprite bind groups this engine has built, one per atlas and
    /// sampling filter: the arena's window, the texture, the sampler and the
    /// two frame fields, all of which outlive a frame. A draw's own bytes
    /// arrive through the dynamic offset, so unlike the old per-draw groups
    /// these are worth keeping — a frame with three images builds three, not
    /// one per draw. Cleared when the arena or a field buffer is rebuilt.
    sprite_binds: HashMap<(u64, u64, bool), BindGroup>,
    /// The bind groups for the pipelines whose entire per-draw state is one
    /// uniform — line, polyline, circle, rectangle, and shape, which adds the
    /// two frame fields — keyed by the pipeline's label. Same reasoning as
    /// `sprite_binds`: the offset changes per draw, the group does not.
    prim_binds: HashMap<&'static str, BindGroup>,
    /// The frame's arena bytes, assembled here and uploaded once, kept
    /// between frames for its capacity alone.
    arena_staging: Vec<u8>,
    /// This window's text caches: the glyph atlas per `(font, size, weight)`
    /// triple (keyed by the font buffer's pointer and the two numbers' bits)
    /// and the shared per-font metrics. Kept between frames so unchanged text
    /// never re-rasterizes and its pixel buffer — and therefore the GPU
    /// texture in `sprite_resources` — keeps a stable identity. A repack (a
    /// newly packed glyph) replaces the buffer and bumps its generation; the
    /// stale texture is evicted from `sprite_resources` right after the text
    /// is expanded. The shaped runs these atlases are drawn from are memoized
    /// per thread instead, in `text::shaped`, because they are shared by the
    /// measuring and the painting of the same label.
    text: text::Caches,
    /// The surface format the current pipelines were built for; they are only
    /// rebuilt when this changes.
    format: Option<TextureFormat>,
    /// True while the presentation surface stores raw linear values —
    /// its format has no hardware sRGB encoding (a browser canvas may
    /// offer no sRGB format, leaving `prefer_srgb_format` nothing to
    /// prefer). The frame then always renders through the offscreen
    /// buffer and the blit pass gamma-encodes on the way to the
    /// window; the shaders' linear-light output has nowhere else to
    /// become the encoded bytes a display expects. An sRGB surface
    /// (`false`, every native surface so far) keeps the direct path.
    linear_surface: bool,
    /// Whether frames render into a float buffer instead of the surface.
    ///
    /// The scene already writes linear light, and an 8-bit sRGB surface
    /// rounds it on the way in: a value over 1.0 — a lamp's core, two
    /// lights landing on one pixel, an emission pushed past white — clips
    /// anything downstream can see it, and every blend composites values
    /// that were already rounded. A float buffer holds the overshoot and
    /// blends without rounding, which is what the lighting model was
    /// written assuming. The cost is one more pass over the window per
    /// frame and twice the bytes of the target, so it is taken only where
    /// the adapter offers `Rgba16Float` as an attachment; where it does
    /// not, frames go to the surface directly, exactly as before.
    hdr_frames: bool,
    /// The watched shader directory, debug builds on filesystem
    /// targets only: `render` polls it, and a passing batch sets
    /// `format` to `None` so the pipelines rebuild by the same road
    /// a surface-format change always took.
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    shaders: crate::shaders::Live,
    /// Millisecond timestamp of the previous rendered frame, used to
    /// compute `dt` (see `now_millis`).
    last_millis: Option<f64>,
    /// The CPU time in milliseconds the engine spent processing the last
    /// completed frame: from just after the frame's surface acquire (the
    /// demo's `process` callback, the scene update, the draw list, and the
    /// command encoding included) to the submission of the frame's command
    /// buffer to the queue — the surface acquire, the present handoff, and
    /// the wait for the next frame excluded. `0.0` before the first frame
    /// completes. Reported to the next frame's `Context` (see
    /// `Context::frame_processing_ms`).
    frame_processing_ms: f64,
    /// The same span as [`Self::frame_processing_ms`] — the engine's CPU
    /// time from just after a frame's surface acquire to the submission of
    /// its command buffer — but zeroed at the top of every frame, so a
    /// frame that skipped before submitting says `0.0` rather than
    /// repeating its predecessor. This is the number an embedded host
    /// reports as its panel's paint cost (see
    /// [`Embedded::last_frame_cpu_ms`](super::embed::Embedded::last_frame_cpu_ms)):
    /// what a panel drew, with the swap chain's waits — the acquire before,
    /// the present handoff after — excluded, because those are the driver
    /// admitting a frame, which is the host's beat paying for the display,
    /// not this panel's drawing.
    frame_cpu_ms: f64,
    /// The surface's present desk, when the surface was attached to one:
    /// the chain — its configure, acquire and present, and every wait the
    /// display makes for them — lives on the desk's thread, and this
    /// engine paints frames and posts them. `None`: this engine carries
    /// its own chain, as frost's own windows always have, because there
    /// the present wait is the loop's clock rather than a toll on
    /// somebody else's.
    desk: Option<desk::Desk>,
    /// Whether the surface about to be attached should go to a desk; set
    /// by [`Self::want_desk`] before the attach that consumes it.
    desk_wanted: bool,
    /// The GPU draw calls the engine issued for the last completed frame:
    /// one per `pass.draw` / `pass.draw_indexed` that actually executed —
    /// draws skipped as off-screen, background, light, or empty (a
    /// degenerate transform, an empty particle batch) are not counted.
    /// `0` before the first frame completes. Reported to the next frame's
    /// `Context` (see `Context::frame_draw_calls`).
    frame_draw_calls: u32,
    /// The GPU draw calls the last completed frame spent on the
    /// `Diagnostics` overlay's own nodes: the tagged subset of
    /// `frame_draw_calls` (see `Context::frame_diagnostic_draw_calls`).
    frame_diagnostic_draw_calls: u32,
    /// Phase-by-phase timing of the frames since the last report, present
    /// only when `FROST_PROFILE` named a file to write (see
    /// [`FrameProfile`]). `None` costs one branch per phase.
    profile: Option<FrameProfile>,
    /// Whether the idle hook ran since the last frame was drawn. Windows
    /// pumps a window's modal move and size loops without ever emitting
    /// `AboutToWait`, and a host that keeps its own machinery — plugin editor
    /// windows, meters, timers — on that hook stops dead for the length of a
    /// drag unless the frame path serves it too. See [`Self::service`].
    idle_served: bool,
    /// Whether the event loop has ever reported that it is about to wait:
    /// proof that this backend emits the hook at all. A backend that never
    /// does would find every frame redundant and never draw, so the judgement
    /// in [`Self::frame_is_redundant`] is only trusted once the wait has been
    /// seen — the same evidence the note in [`Self::idle_served`] rests on.
    wait_seen: bool,
    /// Whether the frame in progress was reached through the event loop's own
    /// wait hook (`idle_served` at the time [`Self::service`] ran). `false`
    /// means the platform was pumping messages around a modal loop — a window
    /// drag — and the frames it produces are its own. See
    /// [`Self::frame_is_redundant`].
    os_pumped: bool,
    /// Whether a key, button, wheel or touch event arrived since the last
    /// frame was drawn: the input a skipped frame must not swallow. See
    /// [`Self::frame_is_redundant`].
    input_seen: bool,
    /// The last window the platform reported moving on this event loop, and
    /// when it said so. Every window on the loop reports — this app's own and a
    /// host's plugin editors alike — and which one is moving is what decides
    /// whose drag a stream of pump frames belongs to. See [`drag_is_ours`].
    last_moved: Option<(WindowId, f64)>,
    /// The window's inner size at the last frame drawn. A size the platform
    /// has moved to since then is content no drawn frame has shown yet, so it
    /// rules a frame out as redundant.
    frame_size: PhysicalSize<u32>,
    /// The pixel size the swap chain is actually configured at — which,
    /// while a drag is in flight, is deliberately not the window's: the
    /// frames drawn between the two are rendered at the window's live size,
    /// carried onto this chain by the blit pass, and scaled to the window by
    /// the compositor (see [`RESIZE_SETTLE_MS`]). `(0, 0)` until the first
    /// configure lands.
    chain_px: (u32, u32),
    /// Whether a resize's frame is being drawn inside its own event (see the
    /// `Resized` arm): Windows draws a new size before its compositor composites
    /// it, and a size correction owed by that frame's `snap_aspect` must not
    /// re-enter the draw it is standing inside.
    #[cfg(windows)]
    resize_drawing: bool,
    /// Whether a `RedrawRequested` is owed to this app: one request is
    /// outstanding at a time, cleared when the event arrives and set again
    /// when a frame is drawn or when the loop is about to wait with nothing
    /// pending. A frame dropped as redundant (see
    /// [`Self::frame_is_redundant`]) deliberately does *not* re-request: the
    /// platform's modal drag pump answers its own redraw requests as fast as
    /// they can be posted, and re-arming there measured 55,000 loop
    /// iterations a second — a core spent posting paints at a window that was
    /// only being moved, and a UI thread no longer able to service anything
    /// else. The wait hook is what picks the stream back up.
    redraw_requested: bool,
    /// When the last `RedrawRequested` arrived, drawn or dropped: the
    /// watchdog in `about_to_wait` re-asks when a request has gone this long
    /// unanswered, which is the only way a request the platform never
    /// answers — an invalidate swallowed by a minimize, say — can cost the
    /// app its frame stream. See [`Self::redraw_requested`].
    last_redraw: f64,
    /// When the last frame finished, or `0.0` before the first. The distance
    /// between frames is the only place the time a stream spends *not* drawing
    /// is visible, and a frame dropped as redundant ends one too.
    frame_end: f64,
    /// Set when the loop went to waiting, cleared by the next frame. Says
    /// whether the gap between two frames ended in a wake-up or in a queue
    /// pumped under the loop by a modal drag.
    waited_since_frame: bool,
    /// The expected frame rate in Hz: the refresh rate of the monitor the
    /// window sits on, as winit reports it. `None` when vsync is off
    /// (presentation is uncapped) or the rate is unknown; see
    /// `Context::expected_fps`.
    expected_fps: Option<f32>,
    /// The scene drawn every frame, after the process runs.
    scene: Scene,
    /// The physical keys currently held down, updated as keyboard events arrive.
    keys: HashSet<KeyCode>,
    /// The character each held physical key typed as it went down, under
    /// the user's current keyboard layout, oldest press first —
    /// `Context::char_down` reads it, `Context::chars_held` walks it. Each
    /// entry names its physical code, so a release removes exactly what
    /// its press recorded no matter which modifiers moved in between, and
    /// the character a shortcut matches never changes while the key is
    /// held. A list, not a map: two keys held at once are two characters,
    /// and the order they arrived in is the order the hands played them.
    typed: Vec<(KeyCode, char)>,
    /// The physical code of the most recent key press, so a character the
    /// host reports as its own event (see [`Self::note_key_char`]) can find
    /// the key that typed it. A windowed app never needs the pairing — its
    /// press carries the character — but a host translates key events and
    /// text events separately, which is how every GUI toolkit sends them.
    last_pressed: Option<KeyCode>,
    /// The `Config`'s escape policy: when true, an Escape press ends
    /// the app; when false the key belongs to the process, which
    /// closes through `Context::exit` when it means to (see
    /// `Config::escape_exits`).
    escape_exits: bool,
    /// The `Config`'s close-button policy (see `Config::close_exits`):
    /// when false, the request waits one frame for the process to ask
    /// (`Context::close_requested`).
    close_exits: bool,
    /// A close request waiting for the next frame's process.
    close_request: bool,
    /// Raised by the process through `Context::exit`: the frame is
    /// drawn as asked and the loop then closes.
    exit_requested: bool,
    /// Whether the frame's `Context` key reads answer dead (see
    /// `Context::set_keys_frozen`).
    keys_frozen: bool,
    /// The mouse cursor's position in physical pixels, `(0, 0)` at the
    /// window's upper-left corner, or `None` when the cursor is outside the
    /// window. Updated as cursor events arrive; `render` maps it into the
    /// frame's user space (logical pixels, or the fixed render size) on
    /// every frame.
    mouse: Option<[f32; 2]>,
    /// The mouse buttons currently held down, updated as mouse input
    /// events arrive.
    mouse_buttons: HashSet<MouseButton>,
    /// The mouse wheel's vertical movement in lines, accumulated as wheel
    /// events arrive since the previous frame and reset after the frame's
    /// `Context` reports it (see `Context::mouse_wheel`).
    mouse_wheel: f32,
    /// The gamepad controller, or `None` when gilrs could not open the
    /// platform's input devices (then `Context::gamepads` is empty). The
    /// buttons and axes of every connected gamepad are tracked by gilrs
    /// itself and refreshed as its events are drained in `about_to_wait`.
    gilrs: Option<Gilrs>,
    process: P,
}

/// A bind group layout and pipeline layout for a pipeline whose entire
/// per-draw state is one uniform: that uniform, reached by a dynamic offset
/// and bound `size` bytes wide, which is the width of the arena run the draw
/// owns — so a draw reads its own parameters and nothing past them.
///
/// Written out rather than derived for the same reason as [`sprite_layouts`],
/// and by the same argument: an auto layout reads the shader's
/// `var<uniform>` as a fixed binding and leaves a dynamic offset nowhere to
/// go. wgpu validates the pair against the shader when the pipeline is built,
/// which happens on every frame of every test, so a uniform that changes size
/// or a binding that moves fails there.
pub(crate) fn slot_layouts(device: &Device, label: &'static str, size: u64) -> PipelineLayout {
    let bind = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: NonZeroU64::new(size),
            },
            count: None,
        }],
    });
    device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(&bind)],
        immediate_size: 0,
    })
}

/// The shape pipeline's layout: the arena window above, plus the two frame
/// fields it reads for lighting at bindings 1 and 2, which are shape.wgsl's
/// own. The fields are bound whole — a storage buffer takes no dynamic offset,
/// and there is one of each per frame — so a shape's bind group is shared by
/// every shape in the frame even though the uniform inside it is not.
pub(crate) fn shape_layouts(device: &Device, label: &'static str) -> PipelineLayout {
    let bind = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(SHAPE_UNIFORM_BYTES),
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 2,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(&bind)],
        immediate_size: 0,
    })
}

/// The sprite pipeline's bind group layout and pipeline layout, written
/// out instead of derived. The reason is binding 0: the frame's uniform
/// arena is reached by a *dynamic offset*, and an auto layout reads the
/// shader's `var<uniform>` as a fixed one, leaving the offset nowhere to
/// go. Every other entry is sprite.wgsl's own — the image, the sampler,
/// and the two frame fields, all fragment-stage — copied one for one, so
/// the pair is only correct while it matches the file; wgpu validates
/// them against each other when the pipeline is built, which is every
/// frame of every test, and a binding that moves or changes type fails
/// there rather than painting anything wrong.
/// How an additive draw lands in the two attachments: its light is added,
/// scaled by its own alpha, and its alpha is added too.
///
/// The house rule about what the two channels mean still holds — rgb is
/// radiance, alpha is coverage, the blend does the rest — and only the last
/// clause changes its reading. Coverage here is not how much of the world
/// the fragment hides but how much light it deposits, which is what an
/// authored glow sprite is drawn out of: a ramp that fades to nothing at its
/// edge has to *add* its falloff to the wall behind it, because a wall
/// covered by a dark bell is a wall with a hole in it rather than a wall in
/// lamp-light. It applies to both attachments for the same reason the alpha
/// rule does — the frame's color and the emissive channel are composited on
/// one set of terms — so one sprite is at once the visible core of a source
/// and the light the chain goes on to blur.
///
/// Alpha adds with a factor of one rather than `SrcAlpha`, so coverage
/// accumulates in step with the light it is describing instead of being
/// squared on the way in. A frame's alpha can therefore pass 1.0 under a
/// glow; it is written to the window, where it clamps, and nothing inside
/// the engine reads it.
///
/// This is not [`wgpu::BlendState::ADDITIVE`], which adds with a source
/// factor of one and so assumes rgb that has been premultiplied by alpha
/// already. Frost's textures carry straight alpha — the ramp lives in the
/// alpha channel and the rgb beside it stays the lamp's color at full — so
/// the ramp has to scale the rgb in the blend or the transparent border of a
/// glow sprite adds a square of light around it.
pub(crate) const ADDITIVE_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

pub(crate) fn sprite_layouts(device: &Device) -> (BindGroupLayout, PipelineLayout) {
    let bind = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("sprite bind group layout"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    // A sprite uniform, and no less: the bound window is
                    // what the offset slides, so this is also the only
                    // part of the arena a draw can read.
                    min_binding_size: NonZeroU64::new(SPRITE_UNIFORM_BYTES),
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 2,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 3,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 4,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let pipeline = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("sprite pipeline layout"),
        bind_group_layouts: &[Some(&bind)],
        immediate_size: 0,
    });
    (bind, pipeline)
}

impl<P: Process> Frost<P> {
    /// The app's initial state: the GPU is ready, but there is no window
    /// and no surface yet — `attach_window` creates both.
    #[allow(clippy::too_many_arguments)] // the full GPU setup and config arrive at once
    pub(crate) fn new(
        instance: Instance,
        adapter: Adapter,
        device: Device,
        queue: Queue,
        vsync: bool,
        frame_latency: u32,
        window_size: Option<[u32; 2]>,
        window_size_px: Option<[u32; 2]>,
        fullscreen: bool,
        resizable: bool,
        render_size: Option<[u32; 2]>,
        blit_filter: SpriteFilter,
        bloom: f32,
        tone_map: f32,
        escape_exits: bool,
        close_exits: bool,
        scene: Scene,
        process: P,
    ) -> Self {
        // The particle batch's index buffer is surface-format independent,
        // so it is built here: every instance is one quad,
        // `[0, 1, 2, 2, 1, 3]`. It is written before any draw can run, so a
        // `write_buffer` upload has no hazard.
        let particle_index_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("particle index buffer"),
            size: 24,
            usage: BufferUsages::INDEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut index_bytes = [0u8; 24];
        for (i, v) in [0u32, 1, 2, 2, 1, 3].iter().enumerate() {
            index_bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        queue.write_buffer(&particle_index_buffer, 0, &index_bytes);

        // The light field buffer starts at its minimum size — the header
        // plus one vec4, the WGSL layout's minimum binding size: even a
        // frame with no lights binds it (the shaders read the field to
        // fetch the ambient), and it only grows when the light count peaks
        // higher.
        let field_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("light field buffer"),
            size: LIGHT_FIELD_BUFFER_MIN as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // The occluder field buffer starts at its minimum size, the same
        // WGSL minimum binding size as the light field buffer: even a
        // frame with no occluders binds it (the shaders read the field's
        // count), and it only grows when the occluder count peaks higher.
        let occluder_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("occluder field buffer"),
            size: OCCLUDER_FIELD_BUFFER_MIN as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // A sprite uniform slot must hold the uniform (112 bytes) and start on
        // a multiple of the device's uniform-offset alignment, because a
        // dynamic offset must be aligned: 256 bytes on every backend
        // measured so far.
        let arena_stride = {
            let align = device.limits().min_uniform_buffer_offset_alignment as u64;
            SPRITE_UNIFORM_BYTES.max(align).next_multiple_of(align)
        };

        // The particle pipeline's bind group always carries a texture and a
        // sampler: a sprite batch binds its image, and the SDF kinds —
        // circles and rectangles, which never sample — bind this 1x1 white
        // placeholder. It is surface-format independent, so it is built
        // here, like the particle index buffer.
        let placeholder_texture = device.create_texture(&TextureDescriptor {
            label: Some("particle placeholder texture"),
            size: Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8UnormSrgb,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // One texel is a pitch of 4, which WebGPU refuses as readily as an
        // ant's 3864 — see [`pad_rows`]. The placeholder pays the same row
        // padding as any authored picture, because a placeholder whose
        // upload was silently refused is a white square made of garbage.
        let (placeholder_pixels, placeholder_pitch) = pad_rows(&[255, 255, 255, 255], 1, 1, 4);
        queue.write_texture(
            TexelCopyTextureInfo {
                texture: &placeholder_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            &placeholder_pixels,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(placeholder_pitch),
                rows_per_image: None,
            },
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let particle_placeholder = (
            placeholder_texture.create_view(&TextureViewDescriptor::default()),
            device.create_sampler(&SamplerDescriptor {
                label: Some("particle placeholder sampler"),
                address_mode_u: AddressMode::ClampToEdge,
                address_mode_v: AddressMode::ClampToEdge,
                address_mode_w: AddressMode::ClampToEdge,
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                mipmap_filter: MipmapFilterMode::Nearest,
                lod_min_clamp: 0.0,
                lod_max_clamp: f32::MAX,
                compare: None,
                anisotropy_clamp: 1,
                border_color: None,
            }),
        );
        // One sampler per filter, built once for the whole app: the
        // descriptors differ only in the filter mode, so every sprite,
        // glyph atlas, particle image, and tile map of the same filter
        // shares one sampler, and every texture of the same pixels
        // shares one texture — the two axes no longer entangled.
        let sampler_linear = device.create_sampler(&SamplerDescriptor {
            label: Some("linear sampler"),
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Nearest,
            lod_min_clamp: 0.0,
            lod_max_clamp: f32::MAX,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        });
        let sampler_nearest = device.create_sampler(&SamplerDescriptor {
            label: Some("nearest sampler"),
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            mipmap_filter: MipmapFilterMode::Nearest,
            lod_min_clamp: 0.0,
            lod_max_clamp: f32::MAX,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        });

        // The gamepad controller: gilrs opens the platform's input devices
        // and connects every gamepad already present. When it cannot open
        // them (no access to the devices), the app runs without gamepad
        // support rather than failing to start.
        let gilrs = match Gilrs::new() {
            Ok(gilrs) => {
                log::info!(
                    "gamepads: {} connected at startup",
                    gilrs.gamepads().count()
                );
                Some(gilrs)
            }
            Err(err) => {
                log::warn!("gamepad support unavailable: {err}");
                None
            }
        };

        Self {
            instance,
            adapter,
            device,
            queue,
            vsync,
            surface_vsync: vsync,
            frame_latency,
            window_size,
            window_size_px,
            fullscreen,
            resizable,
            render_size,
            blit_filter,
            bloom,
            tone_map,
            window_id: None,
            #[cfg(target_os = "linux")]
            wayland_drop: None,
            window: None,
            window_occluded: false,
            logical_size: (0, 0),
            aspect_pending: None,
            last_resized_px: (0, 0),
            scale: 1.0,
            surface: None,
            surface_gone: None,
            surface_needs_recreation: false,
            surface_format: None,
            // No surface exists yet, and nothing may ask one for a texture
            // until a configure says a swap chain is there.
            surface_unconfigured: true,
            resize_logged: (0, 0, 0, 0),
            resize_pending: PendingResize::default(),
            #[cfg(windows)]
            pump_px: None,
            line_pipeline: None,
            polyline_pipeline: None,
            circle_pipeline: None,
            rect_pipeline: None,
            shape_pipeline: None,
            sprite_pipeline: None,
            sprite_additive_pipeline: None,
            custom_pipelines: HashMap::new(),
            sprite_pipeline_layout: None,
            frame_format: None,
            frame_emissive: None,
            particle_pipeline: None,
            tilemap_pipeline: None,
            blit_pipeline: None,
            blit_target: None,
            particle_index_buffer: Some(particle_index_buffer),
            particle_placeholder,
            sampler_linear,
            sampler_nearest,
            field_buffer,
            occluder_buffer,
            sprite_resources: HashMap::new(),
            uniform_arena: None,
            arena_offsets: Vec::new(),
            prim_binds: HashMap::new(),
            // A dynamic offset must be a multiple of this alignment, and a
            // slot must hold the uniform: 112 bytes rounded up to a multiple
            // of the alignment, which is 256 on every backend measured so
            // far.
            arena_stride,
            sprite_binds: HashMap::new(),
            arena_staging: Vec::new(),
            text: text::Caches::default(),
            format: None,
            linear_surface: false,
            hdr_frames: false,
            #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
            shaders: crate::shaders::Live::new(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("shaders"),
            ),
            last_millis: None,
            frame_processing_ms: 0.0,
            frame_cpu_ms: 0.0,
            desk: None,
            desk_wanted: false,
            frame_draw_calls: 0,
            frame_diagnostic_draw_calls: 0,
            profile: FrameProfile::from_env(now_millis()),
            wait_seen: false,
            // Pumped, not idle: an app driven from outside the event loop —
            // a guest's `step`, a test's — never emits `AboutToWait`, and a
            // frame there is a frame somebody asked for.
            os_pumped: true,
            input_seen: false,
            last_moved: None,
            frame_size: PhysicalSize::new(0, 0),
            chain_px: (0, 0),
            #[cfg(windows)]
            resize_drawing: false,
            redraw_requested: false,
            last_redraw: now_millis(),
            frame_end: 0.0,
            waited_since_frame: false,
            idle_served: false,
            expected_fps: None,
            scene,
            keys: HashSet::new(),
            typed: Vec::new(),
            last_pressed: None,
            mouse: None,
            mouse_buttons: HashSet::new(),
            mouse_wheel: 0.0,
            gilrs,
            process,
            escape_exits,
            close_exits,
            close_request: false,
            exit_requested: false,
            keys_frozen: false,
        }
    }
}

/// The frame and its input, for whoever drives them.
///
/// Everything here is one thing the winit arms used to do inline, lifted so
/// a host that owns the window can ask for the same effect: [`Self::step`]
/// is the body of a redraw, the setters are the arms that write the input
/// state, and [`Self::attach_surface`] is what [`Self::attach_window`] does
/// once a window exists, minus the window. The arms below call these rather
/// than keeping a second copy of the writes, so there is one definition of
/// a frame and one place the held keys live — a process cannot tell a
/// frame drawn by winit from one drawn by a host's timer, and that is the
/// point.
impl<P: Process> Frost<P> {
    /// Takes over a surface the host made: sizes from the host's physical
    /// pixels and scale, configures a swap chain on the format the host
    /// chose, builds the pipelines, and draws the first frame before
    /// returning.
    ///
    /// This is the surviving half of the old `resumed`/`attach_window`
    /// pair for a guest — the half that needed a window only to ask it for
    /// a size, a scale, and something to present to. A lost surface comes
    /// back through here too: the scene, the texture caches, and the
    /// uniform arena ride through a replacement untouched, because none of
    /// them were ever built against a swap chain.
    pub(crate) fn attach_surface(
        &mut self,
        surface: Surface<'static>,
        surface_format: TextureFormat,
        physical: (u32, u32),
        scale_factor: f64,
    ) {
        let scale = scale_factor.max(0.01);
        self.scale = scale as f32;
        self.logical_size = (
            (physical.0 as f64 / scale).max(1.0).round() as u32,
            (physical.1 as f64 / scale).max(1.0).round() as u32,
        );
        // No monitor to ask: with no vsync there is no expected rate, and
        // the host's timer is the only cadence there is (see
        // `Context::expected_fps`).
        self.expected_fps = None;
        if let Some(existing) = self.desk.as_ref() {
            // A rebuilt native surface after a loss — the host's answer
            // to `surface_lost` — and the desk adopts it: same window,
            // same size the frame side already believes, same format.
            // The desk configures the new chain before its next present
            // and clears its own lost flag with the posting.
            self.surface_gone = None;
            self.surface_needs_recreation = false;
            existing.recreate(surface);
            log::info!("present desk adopts a rebuilt surface");
            return;
        }
        if self.desk_wanted {
            // The chain belongs to the desk now: every call the display
            // answers — configure, acquire, present, and the waits that
            // are admission's price — happens on the desk's thread, and
            // no frame drawn here pays for any of them. The frame side
            // keeps what a frame needs: the size to draw at, the format
            // to honour, and the desk's answer to `surface_lost`.
            self.surface_format = Some(surface_format);
            self.format = None;
            self.surface_gone = None;
            self.surface_needs_recreation = false;
            // The desk configures itself before its first present, from
            // its own thread; the frame side never waits on that and
            // never asks, so no unconfigured guard applies here.
            self.surface_unconfigured = false;
            self.chain_px = physical;
            self.desk = Some(desk::Desk::start(
                self.device.clone(),
                self.queue.clone(),
                surface,
                physical,
                desk::DeskConfig {
                    adapter: self.adapter.clone(),
                    host_format: Some(surface_format),
                },
            ));
            log::info!(
                "host surface attached to a present desk ({}x{} @ {:.2}x)",
                self.logical_size.0,
                self.logical_size.1,
                self.scale
            );
            // Settle the format and build the pipelines before the first
            // frame asks for them — the same work the inline attach does
            // through `reconfigure_surface`, now landing in its desk
            // branch: post the size, honour the host's format pin, and
            // build against it.
            self.reconfigure_surface("desk attach");
            return;
        }
        self.surface = Some(surface);
        self.surface_format = Some(surface_format);
        // The new chain has proven nothing yet: the format the old one
        // settled on does not carry over, and until `reconfigure_surface`
        // restates it every frame skips at the guard in `acquire_frame`. A
        // same-format re-attach rebuilds its pipelines once more here — the
        // price of an honest `None` meaning "this chain has no format yet",
        // and once per lost spell is nothing.
        self.format = None;
        self.surface_unconfigured = true;
        // A fresh chain is a fresh chance; the gone spell, if any, ends.
        self.surface_gone = None;
        self.surface_needs_recreation = false;
        log::info!(
            "host surface attached ({}x{} @ {:.2}x)",
            self.logical_size.0,
            self.logical_size.1,
            self.scale
        );
        match self.reconfigure_surface("host attach") {
            Some(config) => log::info!(
                "host surface configured at {}x{}, format {:?}, present_mode {:?}",
                config.width,
                config.height,
                config.format,
                config.present_mode
            ),
            // Say it once, at the call that could not do the work, rather
            // than once per skipped frame for the rest of the session.
            None => log::warn!(
                "host surface would not configure at {}x{}; frames skip until it will",
                physical.0,
                physical.1
            ),
        }
        // Draw before returning: a setup that cannot present says so here,
        // at construction, not at the host's first timer tick.
        self.render();
    }

    /// One frame, from whoever asks: settle a resize that has come to rest,
    /// then draw. This is the whole of what a redraw does — for winit's loop
    /// the `RedrawRequested` arm below, for a host [`crate::embedded`] — and
    /// it says nothing about who should be woken next, because that is not
    /// frost's business any more than choosing the cadence is.
    pub(crate) fn step(&mut self) {
        let t_frame = now_millis();
        let waited = std::mem::take(&mut self.waited_since_frame);
        if let Some(profile) = self.profile.as_mut()
            && self.frame_end > 0.0
        {
            profile.idle(t_frame - self.frame_end, waited);
        }
        self.apply_pending_resize();
        self.render();
        if let Some(profile) = self.profile.as_mut() {
            let draws = self.frame_draw_calls;
            profile.frame(now_millis() - t_frame, draws, now_millis());
        }
        self.frame_end = now_millis();
        if self.exit_requested {
            log::debug!("process requested exit; the host decides");
        }
    }

    /// What the most recent frame drew, in CPU milliseconds — the span of
    /// [`Self::frame_cpu_ms`], zero for a frame that skipped. An embedded
    /// host reads this after [`Self::step`] to report the panel's own
    /// paint cost to whoever is paying for the frame.
    pub(crate) fn frame_cpu_ms(&self) -> f64 {
        self.frame_cpu_ms
    }

    /// Ask that the next attached surface go to a present desk of its
    /// own: this thread will draw frames and post them, and never make a
    /// chain call. Set before the [`Self::attach_surface`] that consumes
    /// it; a guest in someone else's window is who it is for, and an
    /// engine with a window of its own has no reason to ask — its own
    /// present wait is its loop's clock, which is worth paying for and
    /// worth keeping.
    pub(crate) fn want_desk(&mut self) {
        self.desk_wanted = true;
    }

    /// One phase of the frame in progress, timed from `from` — a
    /// `now_millis` taken immediately before the phase — to now. Records
    /// nothing when `FROST_PROFILE` did not ask for the profile.
    fn note_phase(&mut self, phase: Phase, from: f64) {
        if let Some(profile) = self.profile.as_mut() {
            profile.phase(phase, now_millis() - from);
        }
    }

    /// Serve the application's idle hook from the frame path when the event
    /// loop did not get there first, and say which of the two happened.
    ///
    /// `about_to_wait` is where a host keeps its own machinery alive — the rack
    /// services plugin editor windows and pumps its runtime there — and on
    /// Windows it is not emitted while a window's modal move or size loop is
    /// running. Measured, not assumed: sixty frames of a dragged window, and
    /// the hook called zero times across them while frames kept coming, so the
    /// editors sat frozen for the whole drag. The frames are what the drag
    /// produces, so the hook rides along with them. The wait hook notes that
    /// it ran ([`Self::idle_served`]) and a frame that finds the note serves
    /// nothing, so the hook still runs at most once per loop iteration.
    ///
    /// The note is also how a frame learns it came from a pump rather than a
    /// wait, which is what [`Self::frame_is_redundant`] asks.
    fn service(&mut self, event_loop: &ActiveEventLoop) {
        self.os_pumped = std::mem::take(&mut self.idle_served);
        if self.os_pumped {
            return;
        }
        let t_hook = now_millis();
        self.process.native_about_to_wait(event_loop);
        self.note_phase(Phase::Wait, t_hook);
    }

    /// Whether the frame in progress has nothing to show that the last drawn
    /// frame did not already show, and may be dropped.
    ///
    /// A window drag is a second event loop. Windows runs a modal message
    /// pump for the length of a title-bar or border drag, and that pump keeps
    /// posting the redraws frost re-arms: measured on the rack, a dragged
    /// window produced frames at 43–79 a second, and the time each one spent
    /// was not the ~3.5 ms of drawing — `acquire` alone waited 4.5–15 ms, up
    /// to 81 ms, because a frame queued behind a chain busy presenting to a
    /// compositor that is itself busy moving a window. The drag's own motion
    /// is what those frames were competing with, and it was losing: the
    /// window moved in jumps.
    ///
    /// A frame drawn while the pump is driving shows the same picture as the
    /// one already on the panel — the window's content has not changed, only
    /// where the compositor is putting it — so it is dropped, the compositor
    /// stretches the frame it has, and **no other is asked for**. That last
    /// part is not a refinement: the first build of this drop re-armed every
    /// dropped frame, and measured itself into the ground. A dragged rack
    /// window reached 55,044 dropped frames in two seconds — 27,000 loop
    /// iterations a second, a whole core spent posting paints at a window that
    /// was only being moved, with the rack's editors, its audio and its other
    /// windows queueing behind those posts. The drag felt fine and the run
    /// ended with a window that would not close.
    ///
    /// So the stream stops here, and the wait hook picks it up: `about_to_wait`
    /// asks for a frame whenever it finds none outstanding (see
    /// [`Self::redraw_requested`]). One dropped frame per pump, silence for
    /// its length, drawing again the instant the pump lets go. Nothing of the
    /// app runs during those milliseconds, which is exactly what they are
    /// worth: the thread belongs to the drag.
    ///
    /// Anything genuinely new overrides the judgement: input the process has
    /// not seen yet, a size the window has moved to — the chain is the old
    /// one and a rebuild is owed — a pending resize coming due, a close
    /// question the process is owed, and an exit, whose last frame has to be
    /// drawn before the loop ends. Animation is the price: a meter freezes for
    /// the length of its own window's drag, which is what the pointer's own
    /// motion is worth. Once the pump ends the wait hook returns, and every
    /// frame after it is drawn again — and a loop that has never been seen
    /// waiting at all ([`Self::wait_seen`]) is never assumed to be pumping.
    ///
    /// The silence belongs to the window being dragged, and to that one only. A
    /// host's plugin editors sit on this same event loop, their moves arrive
    /// here, and the pump dragging one of them drives this app's redraws too.
    /// Measured with two editors open and one of them dragged across the screen:
    /// the rack was asked 117 times in 2.26 s, drew one frame and dropped 116 —
    /// it sat still for the whole drag of a window that is not it, while the
    /// editors went on painting at 43–63 fps off the frames it had thrown away.
    /// A frame is therefore redundant only while *its* window is the one moving;
    /// see [`drag_is_ours`].
    fn frame_is_redundant(&self, window_id: WindowId) -> bool {
        // Only this app's own window is ever judged. A request from another
        // window — a host's plugin editor, for one — is that window's pixels,
        // and a discarded `RedrawRequested` leaves its region validated: the
        // window would keep showing whatever was underneath it.
        if self.window_id != Some(window_id) {
            return false;
        }
        if self.os_pumped
            || !self.wait_seen
            || self.input_seen
            || self.exit_requested
            || self.close_request
        {
            return false;
        }
        // Somebody else's drag: this window's picture is as still as ever, and
        // the compositor is busy elsewhere, but it is not being moved.
        if !drag_is_ours(self.last_moved, window_id, now_millis()) {
            return false;
        }
        if self.resize_pending.size.is_some() {
            return false;
        }
        // No window means no event loop of frost's drawing this frame: a
        // guest's `step` is a frame somebody asked for, always.
        self.window
            .as_ref()
            .is_some_and(|window| window.inner_size() == self.frame_size)
    }

    /// A size the host reports for the panel this app is embedded in.
    ///
    /// Off macOS this is the drag question with a different asker: a host
    /// steers a live resize too (Tracktion drags a plugin panel, the rack
    /// drags its window and lays its editors out per step), every step
    /// arrives while the pointer moves. The chain follows each report at
    /// once, because a chain that trails the window is not a cheap chain:
    /// the compositor scales it to the window, and a dragged panel then
    /// alternates between the scaled old picture and the new drawing — the
    /// very flicker this whole path exists to remove — while the driver
    /// forces a rebuild of its own at `acquire` the moment the mismatch
    /// reaches it ([`RESIZE_SETTLE_MS`] holds the measurements of what the
    /// rebuild actually costs, and of that flicker). The one thing that
    /// still waits for the pause is the aspect correction: it answers a
    /// size by moving the window, and moving a window the host is dragging
    /// is the rubber-band this file was written to prevent.
    ///
    /// On macOS the host's size is honoured at once, as it always was: Metal
    /// creates each drawable at the layer's size, there is no teardown to
    /// defer, and a host that states a final rectangle sees it the same beat.
    pub(crate) fn host_resize(&mut self, physical: (u32, u32)) {
        if physical.0 == 0 || physical.1 == 0 {
            return;
        }
        let size = PhysicalSize::new(physical.0, physical.1);
        self.adopt_live_size(size);
        self.resize_if_changed("host");
        if cfg!(target_os = "macos") {
            // The host has spoken: nothing is pending any more, and a later
            // event is just another settled size. macOS also takes its
            // aspect correction the same beat, as it always has.
            self.resize_pending = PendingResize::default();
            self.snap_aspect(size);
        } else {
            self.resize_pending
                .note(physical.0, physical.1, now_millis());
        }
    }

    /// A scale factor the host reports, applied at once — the path a
    /// `ScaleFactorChanged` event always took, which never waited for the
    /// settle: the surface is sized from the current scale on the next
    /// configure, and a density move is one event, not a flight of sizes.
    pub(crate) fn host_scale_factor(&mut self, scale_factor: f32) {
        if (self.scale - scale_factor).abs() <= f32::EPSILON {
            return;
        }
        self.scale = scale_factor;
        self.resize("host scale");
    }

    /// Whether acquisition reported an actual lost native surface. Temporary
    /// occlusion/timeouts skip frames without asking the host to replace it.
    pub(crate) fn surface_lost(&self) -> bool {
        if let Some(desk) = self.desk.as_ref() {
            // The desk is the only thread that ever asks this chain; its
            // verdict is the verdict.
            return desk.surface_lost();
        }
        self.surface_needs_recreation
    }

    /// The scene the engine draws every frame, reachable between frames as
    /// well as from inside one (the `Process` sees the same through
    /// `Context::scene`).
    pub(crate) fn scene(&mut self) -> &mut Scene {
        &mut self.scene
    }

    /// Whether the process asked to leave (see `Context::exit`). Nothing
    /// ends: a windowed app's loop closes on the flag, a guest's host reads
    /// it and decides what an exit means in there.
    pub(crate) fn exit_requested(&self) -> bool {
        self.exit_requested
    }

    /// Answers an exit request without leaving, if the host so chooses.
    pub(crate) fn clear_exit(&mut self) {
        self.exit_requested = false;
    }

    // The input state, one destination per fact. Each of these is the arm it
    // replaces and is called by that arm: the windowed path and the host
    // write the same state, so a process cannot tell them apart.

    /// A physical key went down or up. A press drops any character the key
    /// carried from an earlier hold — an auto-repeat may type a different
    /// one now, and a host sends the character as its own event, which is
    /// what [`Self::note_key_char`] is for.
    pub(crate) fn set_key(&mut self, code: KeyCode, down: bool) {
        if down {
            self.keys.insert(code);
            self.typed.retain(|&(c, _)| c != code);
            self.last_pressed = Some(code);
        } else {
            self.keys.remove(&code);
            self.typed.retain(|&(c, _)| c != code);
        }
    }

    /// The character the most recent press typed, attached to the key that
    /// is still held (see `Context::char_down`). A character with no live
    /// press is the host describing a key frost does not track, and passes.
    pub(crate) fn note_key_char(&mut self, ch: char) {
        if let Some(code) = self.last_pressed
            && self.keys.contains(&code)
        {
            self.typed.retain(|&(c, _)| c != code);
            self.typed.push((code, ch));
        }
    }

    /// The cursor, in the physical pixels winit reports and [`Self::mouse`]
    /// keeps — the space the frame's canvas works in.
    fn set_cursor_physical(&mut self, x: f32, y: f32) {
        self.mouse = Some([x, y]);
    }

    /// The cursor moved, in the host's **logical** pixels (the unit its own
    /// widgets count in), y down from the surface's corner. The scale the
    /// host reported turns them into the physical pair the frame works in;
    /// a host whose events already carry physical pixels would otherwise
    /// have to know which of the two this is.
    pub(crate) fn set_cursor(&mut self, x: f64, y: f64) {
        let scale = self.scale as f64;
        self.set_cursor_physical((x * scale) as f32, (y * scale) as f32);
    }

    pub(crate) fn invalidate_cursor_position(&mut self) {
        self.mouse = None;
    }

    /// The cursor left the surface: its position reads as absent, and held
    /// buttons are dropped because a release outside may never arrive.
    pub(crate) fn cursor_left(&mut self) {
        self.invalidate_cursor_position();
        self.mouse_buttons.clear();
    }

    /// A mouse button went down or up.
    pub(crate) fn set_mouse_button(&mut self, button: MouseButton, down: bool) {
        if down {
            self.mouse_buttons.insert(button);
        } else {
            self.mouse_buttons.remove(&button);
        }
    }

    /// Wheel movement in lines, accumulated until the frame's `Context`
    /// reports it (see `Context::mouse_wheel`). A host holding pixel deltas
    /// divides by the nominal 120 first, the conversion the wheel arm
    /// applies.
    pub(crate) fn scroll(&mut self, dy: f32) {
        self.mouse_wheel += dy;
    }

    /// Focus went away, so nothing stays held: the releases may never
    /// arrive, exactly as for a windowed app whose window was tabbed away
    /// from. Gaining focus remembers nothing.
    pub(crate) fn set_focused(&mut self, focused: bool) {
        if focused {
            return;
        }
        self.keys.clear();
        self.typed.clear();
        self.last_pressed = None;
        self.mouse = None;
        self.mouse_buttons.clear();
    }

    /// The OS is dragging a file over the surface, and `None` says that drag
    /// has left it. [`Process::file_hovered`], through the door a guest needs:
    /// the windowed path calls that hook straight from its window events, and a
    /// panel inside someone else's window has no window events of its own.
    pub(crate) fn note_file_hovered(&mut self, path: Option<PathBuf>) {
        self.process.file_hovered(path);
    }
    /// A file landed on the surface — [`Process::file_dropped`], same door. The
    /// hover is cleared here before the landing is announced, so a process that
    /// draws a drop target from the hover alone stops drawing it the moment the
    /// file is taken, and whoever forwards a drop cannot get that order wrong by
    /// accident. The windowed path comes through this door too — `DroppedFile`
    /// below calls it — which is the reason the order has one owner: two callers
    /// keeping the same two-line ritual is how one of them stops keeping it.
    pub(crate) fn note_file_dropped(&mut self, path: PathBuf) {
        self.process.file_hovered(None);
        self.process.file_dropped(path);
    }

    /// Whether the process would use `path` — [`Process::file_wanted`], and a
    /// question only a guest's host window asks. It takes `&self` because the
    /// platform wants its answer in the middle of a drag, between frames, when
    /// there is no frame to ask in.
    pub(crate) fn file_wanted(&self, path: &Path) -> bool {
        self.process.file_wanted(path)
    }
}

impl<P: Process> ApplicationHandler for Frost<P> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.surface.is_some() {
            return;
        }
        self.attach_window(create_window(
            event_loop,
            self.window_size,
            self.window_size_px,
            self.fullscreen,
        ));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Wayland drops arrive on winit's own `wl_display`, on an event
        // queue winit never reads (0.30 has no `wl_data_device` code).
        // The queue wakes the loop through the same fd winit polls, so by
        // the time we are here there may be a drag offer to dispatch —
        // pump before handing the idle moment to the process. X11 keeps
        // its `DroppedFile` window-event path untouched.
        #[cfg(target_os = "linux")]
        if let Some(dnd) = self.wayland_drop.as_mut() {
            for event in dnd.pump() {
                match event {
                    // The coordinates come from the data device because the
                    // compositor confines the real pointer to the drag icon it
                    // draws: winit's cursor events stop when a drag starts, so
                    // without these the drop has no position and lands at the
                    // end of the rack. `set_cursor` takes the same
                    // surface-local logical points `wl_pointer.motion` would
                    // have carried, which is what makes the pointer behave for
                    // the rack exactly as it does for a host cursor.
                    WaylandDropEvent::HoverStart { point } => {
                        self.set_cursor(point[0] as f64, point[1] as f64);
                        self.process.file_hovered(Some(std::path::PathBuf::new()));
                    }
                    WaylandDropEvent::HoverMove { point } => {
                        self.set_cursor(point[0] as f64, point[1] as f64);
                    }
                    // The preview clears, the pointer stays: the compositor
                    // sends `leave` right before `drop`, and the drop has to
                    // land where the icon was.
                    WaylandDropEvent::HoverEnd => self.process.file_hovered(None),
                    WaylandDropEvent::Dropped(paths) => {
                        // The same door the winit arm uses, for the same reason:
                        // the hover clears, then the files. A third copy of that
                        // order is how one of them ends up disagreeing with the
                        // other two about when the preview goes away.
                        for path in paths {
                            self.note_file_dropped(path);
                        }
                    }
                }
            }
        }
        let t_wait = now_millis();
        self.process.native_about_to_wait(event_loop);
        self.note_phase(Phase::Wait, t_wait);
        // The hook ran; the frame that follows this wait owes it nothing.
        self.wait_seen = true;
        self.idle_served = true;
        self.waited_since_frame = true;
        #[cfg(not(target_arch = "wasm32"))]
        if self.window_occluded && !self.process.render_when_occluded() {
            // There is no present to pace a hidden window. Keep maintenance
            // hooks alive without requesting frames or polling continuously.
            let deadline =
                hidden_wake_deadline(std::time::Instant::now(), event_loop.control_flow());
            event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(deadline));
        }
        // A frame dropped as redundant (see [`Self::frame_is_redundant`])
        // asks for no other, which is the one gap in the continuous stream —
        // and the drag's pump is quieter for it. Here the loop is waiting on
        // its own accord, which is exactly when drawing is safe again, so
        // this is where the outstanding request is made whole: the window
        // resumes on its own the moment the pump lets go, rather than waiting
        // for someone to move the mouse.
        let unanswered = now_millis() - self.last_redraw > LOST_REDRAW_MS;
        if (!self.redraw_requested || unanswered)
            && (!self.window_occluded || self.process.render_when_occluded())
            && let Some(window) = self.window.as_ref()
        {
            window.request_redraw();
            self.redraw_requested = true;
        }
        // Drain the gamepad events accumulated since the last poll, so the
        // state gilrs keeps for its connected gamepads is current before
        // the loop waits for new events. gilrs applies every input event
        // to that state itself; only the connect and disconnect
        // transitions need a log line here.
        if let Some(gilrs) = &mut self.gilrs {
            while let Some(event) = gilrs.next_event() {
                match event.event {
                    EventType::Connected => log::info!("gamepad {:?} connected", event.id),
                    EventType::Disconnected => {
                        log::info!("gamepad {:?} disconnected", event.id)
                    }
                    _ => {}
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // A key, a button, a wheel notch or a touch is information the
        // process has not had yet, and a frame dropped as redundant (see
        // [`Self::frame_is_redundant`]) must not swallow it. Marked before
        // the process is asked, because a host that handles the event itself
        // returns below and the mark would never be made.
        //
        // Pointer *motion* is deliberately not on that list: Windows keeps
        // sending moves to the window under the cursor while a title-bar drag
        // runs, which is exactly the frame the pump keeps asking for and the
        // one that shows nothing new. Where the loop waits normally, a
        // hovering cursor is drawn anyway. And only this app's own window
        // counts: a host's editor window taking a click is that window's
        // business, served on the idle hook, not a reason to redraw this one.
        if self.window_id == Some(window_id)
            && matches!(
                event,
                WindowEvent::KeyboardInput { .. }
                    | WindowEvent::MouseInput { .. }
                    | WindowEvent::MouseWheel { .. }
                    | WindowEvent::Touch(_)
            )
        {
            self.input_seen = true;
        }
        // Which window the platform is moving, noted before the process is
        // asked because a host that takes the move for itself — every plugin
        // editor does — returns below, and this app still has to know whose
        // drag the frames arriving now belong to. See [`drag_is_ours`].
        if matches!(event, WindowEvent::Moved(_)) {
            self.last_moved = Some((window_id, now_millis()));
        }
        if self
            .process
            .native_window_event(event_loop, window_id, &event)
        {
            return;
        }
        match event {
            WindowEvent::DroppedFile(path) => self.note_file_dropped(path),
            WindowEvent::HoveredFile(path) => self.process.file_hovered(Some(path)),
            WindowEvent::HoveredFileCancelled => self.process.file_hovered(None),
            WindowEvent::KeyboardInput { event, .. } => {
                // Debug, not info: this arrives for every press, every release
                // and every auto-repeat the OS sends while a key is held, and it
                // dumps the whole event struct — a held key is dozens of lines a
                // second, which makes `RUST_LOG=info` unreadable for anyone
                // looking for the handful of things worth knowing at that level.
                // Everything else at info here is a once-per-run fact.
                log::debug!("key event: {event:?}");
                // Track the held physical keys so `Context::key_down` can
                // report them to the process on the next frame.
                if let PhysicalKey::Code(code) = event.physical_key {
                    match event.state {
                        ElementState::Pressed => self.set_key(code, true),
                        ElementState::Released => self.set_key(code, false),
                    }
                    // Record what a press typed so shortcuts can follow the
                    // character of the user's layout instead of the
                    // US-anchored physical position. See [`typed_char`] for
                    // what counts as a typed character, which is where the
                    // space bar's fight with this door is told.
                    if event.state == ElementState::Pressed
                        && let Some(ch) = typed_char(&event.logical_key)
                    {
                        self.typed.push((code, ch));
                    }
                }
                if self.escape_exits
                    && event.state == ElementState::Pressed
                    && event.logical_key == NamedKey::Escape
                {
                    log::info!("escape pressed, exiting");
                    event_loop.exit();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                // `position` is already in physical pixels, the same space
                // the frame's `Canvas` works in; flip it to user coordinates
                // when building the `Context`. A host's cursor arrives in
                // logical ones and comes through `set_cursor` instead.
                self.set_cursor_physical(position.x as f32, position.y as f32);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.set_mouse_button(button, state == ElementState::Pressed);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // Accumulate the vertical movement in wheel lines:
                // `LineDelta` is already in lines, and `PixelDelta` is
                // converted at the nominal 120 pixels per line. The frame's
                // `Context` reports the accumulated delta and resets it, so
                // several notches in one frame add up and an unread frame
                // discards them.
                match delta {
                    MouseScrollDelta::LineDelta(_, y) => self.scroll(y),
                    MouseScrollDelta::PixelDelta(position) => {
                        self.scroll(position.y as f32 / 120.0)
                    }
                }
            }
            // A release outside the window may never arrive, so the held
            // buttons go with the cursor.
            WindowEvent::CursorLeft { .. } => self.cursor_left(),
            // Key and button releases may never arrive when the window
            // loses focus, so nothing stays held. The cursor position may
            // likewise be stale.
            WindowEvent::Focused(false) => self.set_focused(false),
            WindowEvent::CloseRequested => {
                if self.close_exits {
                    log::info!("window close requested, exiting");
                    event_loop.exit();
                } else {
                    // The process owns the question: the request waits
                    // for the next frame's `Context::close_requested`
                    // and the window stands meanwhile.
                    log::info!("window close requested, asking the process");
                    self.close_request = true;
                }
            }
            WindowEvent::Resized(size) => {
                // Layout at once (off macOS), chain deferred: see
                // `note_resize` and `adopt_live_size`. `size` is the
                // physical client size.
                if size.width > 0 && size.height > 0 {
                    // The rectangle has landed: whatever the pump was
                    // drawing ahead of is now simply the window's size,
                    // and the truth check in `render` reads the same
                    // rectangle the records do again. If the pump's last
                    // answer was *this* rectangle, its frame is already
                    // presented — the draw below would paint the same
                    // pixels a second time, a full frame's cost at every
                    // step of a pumped drag.
                    #[cfg(windows)]
                    let painted_by_pump = self.pump_px == Some((size.width, size.height));
                    #[cfg(windows)]
                    {
                        self.pump_px = None;
                    }
                    self.note_resize(size);
                    #[cfg(not(target_os = "macos"))]
                    {
                        self.adopt_live_size(size);
                        self.resize_if_changed("resized");
                    }
                    // Windows draws a resized window inside the resize
                    // message, not after it — and it must be answered that
                    // way, because DWM composites the new rectangle the
                    // moment the message ends. A frame drawn afterwards
                    // reaches a compositor that has already composed the
                    // chain's old content across the fresh pixels, and at a
                    // drag's rate of a size every 8–16 ms those two pictures
                    // alternate visibly: a strip beside the cursor flickering
                    // between sizes. Drawing here — render and present, both
                    // before returning — costs the frame it costs, on a chain
                    // this message just resized to the window's pixels (see
                    // [`RESIZE_SETTLE_MS`] for why it waits for nothing), and
                    // means the new rectangle is composed with the live
                    // layout in it from its first frame. (`resize_drawing`
                    // keeps a correction this frame's own `snap_aspect` asks
                    // for from re-entering the draw; that size lands on the
                    // next regular frame, one beat late in a message the user
                    // never sees.)
                    #[cfg(windows)]
                    if !self.resize_drawing && self.surface.is_some() {
                        self.resize_drawing = true;
                        self.input_seen = false;
                        if let Some(window) = self.window.as_ref() {
                            self.frame_size = window.inner_size();
                        }
                        // The bookkeeping runs either way; only the frame
                        // is owed, and a pump that drew this exact size
                        // already paid it.
                        if !painted_by_pump {
                            self.step();
                        }
                        self.resize_drawing = false;
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale = scale_factor as f32;
                // The scale moved, so every pixel the layout holds was
                // divided by the wrong factor — re-derive it from the
                // window before the rebuild, and drop a pending physical
                // size measured against the old one (its window, not its
                // maths, may still be right; the settle will hear a fresh
                // report if not). macOS keeps the path it has always run.
                #[cfg(not(target_os = "macos"))]
                {
                    if let Some(window) = self.window.as_ref() {
                        self.adopt_live_size(window.inner_size());
                    }
                    self.resize_pending = PendingResize::default();
                }
                self.resize("scale factor");
            }
            // Whether the window is on a screen at all. A window macOS has
            // parked on another Space keeps being driven by its own redraw
            // source under the default game policy; applications can opt out.
            // A run whose window went occluded therefore measures something
            // other than what the display shows; a fullscreen number is only
            // worth what the log says about this.
            WindowEvent::Occluded(occluded) => {
                log::info!("window occluded: {occluded}");
                self.window_occluded = occluded;
                if !occluded && !self.process.render_when_occluded() {
                    self.last_millis = None;
                    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                // Whatever was outstanding has arrived.
                self.redraw_requested = false;
                self.last_redraw = now_millis();
                if self.window_occluded && !self.process.render_when_occluded() {
                    // Discard a redraw queued just before occlusion as well.
                    return;
                }
                // A drag of this or any other window can reach a frame without
                // the loop ever waiting, and a host's editor windows are
                // serviced on the wait hook: serve it here if it was skipped.
                self.service(event_loop);
                if self.frame_is_redundant(window_id) {
                    // A frame the modal pump asked for with nothing new to
                    // show: draw nothing, and ask for no other. The asking is
                    // what makes this the whole fix — a pump answers a redraw
                    // request as fast as it can be posted, so re-arming here
                    // spends a core on the pump instead of on the drag.
                    if let Some(profile) = self.profile.as_mut() {
                        profile.skipped(now_millis());
                    }
                    self.frame_end = now_millis();
                    return;
                }
                // From here the frame is real: the input it was measured
                // against is spent, and the size it covers is the size the
                // next frame is measured against.
                self.input_seen = false;
                if let Some(window) = self.window.as_ref() {
                    self.frame_size = window.inner_size();
                }
                self.step();
                // A process that asked to leave has its last frame drawn
                // and queued; the loop now ends, exactly as when the
                // window's close button is pressed.
                if self.exit_requested {
                    log::info!("process requested exit");
                    event_loop.exit();
                } else if let Some(window) = self.window.as_ref() {
                    // winit only delivers RedrawRequested after we ask for
                    // it, so request the next frame to keep animation
                    // running continuously.
                    window.request_redraw();
                    self.redraw_requested = true;
                }
            }
            _ => {}
        }
    }
}

/// Recovery follows wgpu's acquisition contract. Temporary lack of a drawable
/// is normal for hidden Metal windows, not evidence of a lost native surface.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SurfaceRecovery {
    Retry,
    Reconfigure,
    Recreate,
}
pub(crate) fn surface_failure(result: &CurrentSurfaceTexture) -> (&'static str, SurfaceRecovery) {
    match result {
        CurrentSurfaceTexture::Occluded => ("surface occluded", SurfaceRecovery::Retry),
        CurrentSurfaceTexture::Timeout => ("surface timeout", SurfaceRecovery::Retry),
        CurrentSurfaceTexture::Outdated => ("surface outdated", SurfaceRecovery::Reconfigure),
        CurrentSurfaceTexture::Lost => ("surface lost", SurfaceRecovery::Recreate),
        CurrentSurfaceTexture::Validation => ("surface validation error", SurfaceRecovery::Retry),
        _ => unreachable!("successful acquisitions are handled before recovery"),
    }
}

/// Keep hidden-window maintenance bounded without postponing an earlier wake
/// requested by the application. Never reuse an expired WaitUntil deadline.
#[cfg(not(target_arch = "wasm32"))]
fn hidden_wake_deadline(
    now: std::time::Instant,
    flow: winit::event_loop::ControlFlow,
) -> std::time::Instant {
    let next = now + std::time::Duration::from_millis(20);
    match flow {
        winit::event_loop::ControlFlow::WaitUntil(deadline) if deadline > now => deadline.min(next),
        _ => next,
    }
}

/// How long a redraw request may go unanswered before the wait hook asks for
/// one again. Long enough that no honest gap in the frame stream reaches it:
/// the longest gap by design is a window drag, and a drag's frames are
/// dropped but still *arrive*, so this clock never runs during one. Short
/// enough that a request the platform swallows costs a hiccup rather than a
/// window. See [`Frost::redraw_requested`].
const LOST_REDRAW_MS: f64 = 250.0;

/// How long a window may go without reporting a move before the drag it was in
/// is taken to be over, and its frames are judged by what it has to show again
/// instead of being taken for the drag's own. A held title bar reports a move
/// every step of the pointer, tens of milliseconds apart, so this is a window
/// let go and nothing else; it is also the longest a window's picture may go
/// without a frame for that reason. See [`drag_is_ours`].
const DRAG_QUIET_MS: f64 = 250.0;

/// Whether the drag in progress is `window_id`'s own: the last window the
/// platform reported moving is this one, and it reported it no more than
/// [`DRAG_QUIET_MS`] ago.
///
/// Windows sends a move for every step of a title-bar or border drag, so a
/// window being held keeps refreshing the stamp, and a quarter of a second
/// without one is a window that has been let go. Nothing unattributed counts
/// either: no move ever, or a move of a different window, leaves the frames
/// drawn. Being wrong in that direction costs one frame of a stream that had
/// nothing new in it; being wrong the other way costs a window its picture,
/// which is the difference the user came here to complain about.
///
/// The identifier is generic so the decision — whose move, and how recent — can
/// be weighed on its own: `winit` hands out one dummy id and no other.
fn drag_is_ours<Id: PartialEq>(moved: Option<(Id, f64)>, window_id: Id, now: f64) -> bool {
    moved.is_some_and(|(moved, at)| moved == window_id && now - at <= DRAG_QUIET_MS)
}

/// The character a key press typed: what a text field inserts, and what
/// [`Context::char_down`] and [`Context::chars_held`] answer from.
///
/// Reading the typed character rather than polling a fixed alphabet is how a
/// field follows the user's keyboard: the Swedish `+` reports the physical
/// position of the US `-`, and `å` has no US position to report, so only the
/// character a press typed can name either of them. winit spells those
/// presses `Key::Character`.
///
/// The space bar is the one printable key it does not. winit carries the DOM
/// key values, where the space bar's name is `Space` and its character is a
/// separate fact, so on Windows the press arrives as `Key::Named(Space)` with
/// no text attached — and a door that reads only spelled characters never
/// hears it. That is not a theoretical gap: `char_down(' ')` has always been
/// false in a windowed frost app, so no panel in this family could name a
/// preset `Classic Rock`, one user found out at the naming field. So the
/// named space is answered with the character it types — which is what every
/// host's own text event already hands (see [`App::note_key_char`], where a
/// DAW's baseview reports space as `" "`), and what the platforms whose key
/// tables spell it out hand directly.
///
/// Only the first character of a press is kept: shortcuts are single
/// characters, and a dead-key or IME sequence starts with the one the keycap
/// shows.
fn typed_char(key: &winit::keyboard::Key) -> Option<char> {
    match key {
        winit::keyboard::Key::Character(text) => text.chars().next(),
        winit::keyboard::Key::Named(NamedKey::Space) => Some(' '),
        _ => None,
    }
}

/// How long a window's size must hold still before the engine corrects the
/// aspect ratio it owes that size — and, on macOS only, how long a reported
/// size waits before the layout and the chain take it at all.
///
/// Off macOS this clock no longer gates the swap chain. An earlier design
/// deferred the rebuild across a drag and drew the drag's frames onto the
/// last settled chain, betting that one teardown per pause beat one per
/// step; the drag that bet lost twice over. A chain behind its window is
/// scaled by the compositor, and during a drag the scaled old picture —
/// whose rightmost column is the app's own background, so the exposed
/// strip reads as a bare fill — alternates with the drawn frames at the
/// pointer's own rate: the flicker this design was supposed to remove.
/// And the deferral saved nothing to spend: `acquire` answers a window that
/// has outgrown its chain with `Outdated`, and repairing that is the same
/// `surface.configure`, measured here at ~6 ms and arriving at most of a
/// real drag's steps whether or not the engine asks for it. So the chain
/// follows every reported size the beat it arrives on, like macOS always
/// did, and what remains for this clock is the one correction that must
/// not chase the pointer: `snap_aspect` answers a size by moving the
/// window, and a window moved mid-drag is the rubber-band.
///
/// The Mac's longer settle guards a second thing: it flies a window into its
/// fullscreen Space at display rate and reports every frame of the flight as
/// a new size, and those sizes belong to no window. Measured on the Mac of
/// `docs/benchmarking.md` §17: four events inside a second — 2056×1286,
/// 1329, 1286, then **1357**, taller than the 1329-point display — and
/// 1286 again, where it sat. Honouring each one allocates drawables for
/// pixels nobody will ever see, so on the Mac the layout waits out the
/// settle as well, and the truth check in `render` lands the flight only
/// once it has landed.
const RESIZE_SETTLE_MS: f64 = if cfg!(target_os = "macos") {
    100.0
} else {
    60.0
};

/// The size a window last asked for, and when: the half of a resize that has
/// not been believed yet. See [`Frost::note_resize`] for the reason it is
/// deferred, and the tests for the sequence it has to survive.
#[derive(Default)]
struct PendingResize {
    size: Option<(u32, u32)>,
    since: f64,
}

impl PendingResize {
    /// A request arrives. It replaces whatever was pending and restarts the
    /// clock, so the size that wins is the last one the platform spoke.
    fn note(&mut self, width: u32, height: u32, now: f64) {
        self.size = Some((width, height));
        self.since = now;
    }

    /// The size worth rebuilding for, once the window has been still for
    /// [`RESIZE_SETTLE_MS`]. Consumed on delivery: one rebuild per settle.
    fn due(&mut self, now: f64) -> Option<(u32, u32)> {
        self.due_after(now, RESIZE_SETTLE_MS)
    }

    /// [`Self::due`] with the settle spelled out, so a test on any platform
    /// can ask about both the Mac's fullscreen flight (100 ms) and the
    /// rebuild settle every other platform runs on (short, because there it
    /// defers only the chain — the layout is already at the reported size).
    fn due_after(&mut self, now: f64, settle_ms: f64) -> Option<(u32, u32)> {
        let (width, height) = self.size?;
        if now - self.since < settle_ms {
            return None;
        }
        self.size = None;
        Some((width, height))
    }
}

/// Monotonic milliseconds since an arbitrary process-start epoch:
/// `std::time::Instant` on native, and the browser's `performance.now()`
/// on wasm — `Instant::now()` panics on wasm32-unknown-unknown, where the
/// clock has to come from the page. Only differences between two calls
/// matter (see `Frost::last_millis`), so the epochs may differ. Shared
/// with the diagnostics overlay, which times its own per-frame update
/// cost with the same clock (see `Diagnostics`).
pub(crate) fn now_millis() -> f64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // `Instant` has no absolute epoch, so pin one at the first call;
        // `elapsed` stays monotonic.
        static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let epoch = *EPOCH.get_or_init(std::time::Instant::now);
        epoch.elapsed().as_secs_f64() * 1000.0
    }
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|window| window.performance())
            .map(|performance| performance.now())
            .unwrap_or(0.0)
    }
}
impl<P: Process> Frost<P> {
    /// Sizes the surface from `window`, builds the pipelines and renders
    /// the first frame.
    ///
    /// Called from [`Self::resumed`] once a window exists; on the web the
    /// window is created before the async GPU setup completes, and this runs
    /// when it does.
    /// Records a close request raised before this app existed — the
    /// web's warm-up path — so the first frames hear it like any other
    /// (see `Context::close_requested`).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn note_close_request(&mut self) {
        self.close_request = true;
    }

    pub(crate) fn attach_window(&mut self, window: Arc<Window>) {
        self.window_id = Some(window.id());
        // Re-arm Wayland drop receiving for this window — replacing any
        // prior receiver drops its connection and device with it. On X11
        // the handles name an Xlib display, `new` says no, and drops
        // keep flowing through winit's `DroppedFile` events.
        #[cfg(target_os = "linux")]
        {
            self.wayland_drop = WaylandDrop::new(&window);
        }
        // winit reports the client area in *physical* pixels, so convert it
        // to logical here; `pixel_size()` multiplies by the scale factor.
        let inner = window.inner_size();
        let scale = window.scale_factor();
        self.scale = scale as f32;
        self.logical_size = (
            (inner.width as f64 / scale).max(1.0).round() as u32,
            (inner.height as f64 / scale).max(1.0).round() as u32,
        );
        log::info!(
            "window created ({}x{} @ {:.2}x)",
            self.logical_size.0,
            self.logical_size.1,
            self.scale
        );

        // The resizability request. The style hint is enough on the
        // well-behaved platforms; XFCE ignores it (per winit), so a
        // non-resizable window also pins its size with hard min/max bounds.
        //
        // Those bounds are NOT a no-op on the web, whatever this comment used
        // to claim: winit's web backend answers `set_min_inner_size` and
        // `set_max_inner_size` by writing `min-width`/`max-width`/`min-height`/
        // `max-height` onto the canvas element, so the page's own canvas
        // arrives clamped to the size it booted at — `width: 560px` on such an
        // element computes to the boot width, and the layout never moves
        // because the clamp, not the style, is the constraint. A browser window
        // is resized by the person using the browser, which is a thing no
        // desktop app asks permission for, so on web the page keeps its own
        // size and nothing pins it.
        if !self.resizable && !cfg!(target_arch = "wasm32") {
            window.set_resizable(false);
            window.set_min_inner_size(Some(inner));
            window.set_max_inner_size(Some(inner));
        }

        // With vsync, presentation runs once per vertical blank, so the
        // expected frame rate is the refresh rate of the monitor the window
        // sits on; without vsync there is no expected rate at all (see
        // `refresh_expected_fps`).
        self.refresh_expected_fps(&window);

        // An `Arc<Window>` is passed by value to `create_surface`, so the
        // resulting `Surface` is 'static without borrowing `self.window`. We
        // keep a clone of the `Arc` for per-frame `request_redraw`.
        let surface = self
            .instance
            .create_surface(window.clone())
            .expect("failed to create wgpu surface");
        // Keep the window for per-frame `request_redraw` (continuous frames).
        self.window = Some(window);
        let pixel_size = self.pixel_size();
        let mut config = surface
            .get_default_config(&self.adapter, pixel_size.0, pixel_size.1)
            .expect("no compatible surface format");
        prefer_srgb_format(&mut config, &surface, &self.adapter);
        // The default config picks the first supported presentation mode;
        // apply the user's vsync request explicitly.
        config.present_mode = present_mode_for(self.vsync);
        if let Some(latency) = self.chain_latency() {
            config.desired_maximum_frame_latency = latency;
        }
        surface.configure(&self.device, &config);
        // There is a swap chain now, so the guard in `acquire_frame` opens.
        self.surface_unconfigured = false;
        self.chain_px = (config.width, config.height);
        self.surface_vsync = self.vsync;
        log::info!(
            "surface configured at {}x{}, format {:?}, present_mode {:?}, latency {}",
            config.width,
            config.height,
            config.format,
            config.present_mode,
            config.desired_maximum_frame_latency
        );
        // The `Auto*` modes resolve inside wgpu to the first concrete mode
        // the backend advertises, so the line above can say `AutoNoVsync`
        // while the swap chain actually runs vsync'd. Mirror that rule here
        // and log the mode the swap chain will actually run in.
        let caps = surface.get_capabilities(&self.adapter);
        let resolved = match config.present_mode {
            PresentMode::AutoVsync => [PresentMode::FifoRelaxed, PresentMode::Fifo]
                .into_iter()
                .find(|m| caps.present_modes.contains(m))
                .unwrap_or(PresentMode::Fifo),
            PresentMode::AutoNoVsync => [
                PresentMode::Immediate,
                PresentMode::Mailbox,
                PresentMode::Fifo,
            ]
            .into_iter()
            .find(|m| caps.present_modes.contains(m))
            .unwrap_or(PresentMode::Fifo),
            other => other,
        };
        log::info!(
            "surface present modes: {:?}, resolved: {:?}{}",
            caps.present_modes,
            resolved,
            if config.present_mode == PresentMode::AutoNoVsync && resolved != PresentMode::Immediate
            {
                " (vsync off but NOT uncapped)"
            } else {
                ""
            }
        );
        // A surface without hardware sRGB puts the encoding on the
        // blit pass (see `App::linear_surface` and `blit.wgsl`).
        self.linear_surface = !config.format.is_srgb();
        self.hdr_frames = Self::float_target(&self.adapter).is_some();
        self.set_up_pipelines(config.format);
        self.format = Some(config.format);
        self.surface = Some(surface);
        // Commit the first frame immediately so the compositor maps the window.
        self.render();
        // Arm the size pump now that the window has a chain and a first
        // frame: from here on, a border drag draws the size it is about
        // to show before showing it (see [`size_pump`]). The context is
        // this `Frost` — it lives exactly as long as the window it is
        // attached from, `run_configured`'s frame, which outlives the
        // event loop whose messages the pump answers, and a window
        // recreated mid-run re-attaches from this same stable address.
        #[cfg(windows)]
        if let Some(window) = self.window.as_ref() {
            use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
            if let Ok(handle) = window.window_handle()
                && let RawWindowHandle::Win32(win32) = handle.as_raw()
            {
                crate::backend::size_pump::attach(
                    Some(win32.hwnd.get()),
                    Self::pump_size_raw,
                    std::ptr::from_mut(self).cast(),
                );
            }
        }
        // On the web, the page shows a "Loading frost…" placeholder until the
        // first frame lands; remove it now that it has.
        #[cfg(target_arch = "wasm32")]
        hide_fallback();
    }

    /// The size pump's answer for a windowed app — draw the frame the
    /// border drag is about to show, inside the message proposing it
    /// (see [`size_pump`]).
    ///
    /// # Safety
    ///
    /// `context` is the `Self` pointer [`Self::attach_window`] registered
    /// for the window the call arrives on: live whenever a message can
    /// carry it (see the attach site), and unborrowed at the moment of
    /// the call, because the sizing loop that produces it runs between
    /// handler dispatches, never inside one — the module doc walks the
    /// stack this argument rests on.
    #[cfg(windows)]
    unsafe extern "system" fn pump_size_raw(
        context: *mut std::ffi::c_void,
        width: u32,
        height: u32,
    ) {
        // SAFETY: the contract above.
        let frost = unsafe { &mut *(context.cast::<Self>()) };
        frost.pump_size((width, height));
    }

    /// Take the size the sizing loop is about to show and put a frame of
    /// it on the screen: the layout adopts it, the chain follows, and
    /// [`Self::render`] draws and presents before returning — while the
    /// rectangle is still only proposed. The same conversions the event
    /// paths apply, so the ordinary `Resized` that arrives once the
    /// rectangle lands finds everything already in place and rebuilds
    /// nothing a second time.
    #[cfg(windows)]
    fn pump_size(&mut self, physical: (u32, u32)) {
        if self.surface.is_none() {
            return;
        }
        let scale = (self.scale as f64).max(0.01);
        self.logical_size = (
            (physical.0 as f64 / scale).max(1.0).round() as u32,
            (physical.1 as f64 / scale).max(1.0).round() as u32,
        );
        self.pump_px = Some(physical);
        self.resize_if_changed("drag lead");
        self.render();
    }

    fn pixel_size(&self) -> (u32, u32) {
        (
            (self.logical_size.0 as f64 * self.scale as f64).max(1.0) as u32,
            (self.logical_size.1 as f64 * self.scale as f64).max(1.0) as u32,
        )
    }

    /// The swap-chain depth to configure, or `None` to leave the surface's
    /// own default alone.
    ///
    /// frost's window gets the `Config`'s depth, with `0` read as `1` —
    /// wgpu maps the depth to `depth + 1` swap-chain images on Vulkan and
    /// Metal, and a chain cannot present with no spare image. A guest gets
    /// `None`: its frames join a chain the host set up, and a host that runs
    /// Mailbox expects the two frames in flight wgpu defaults to.
    fn chain_latency(&self) -> Option<u32> {
        self.window.is_some().then(|| self.frame_latency.max(1))
    }

    /// Reconfigures the swap chain at the window's current size: format
    /// negotiation, the presentation mode the user's vsync request maps
    /// to, the configure itself, and the pipeline rebuild a surface-format
    /// change requires. Shared by the resize path and a runtime vsync flip
    /// (see `apply_vsync_change`); returns the configuration the surface
    /// now runs with, or `None` while no surface exists.
    fn reconfigure_surface(&mut self, why: &'static str) -> Option<SurfaceConfiguration> {
        let t_chain = now_millis();
        if let Some(desk) = self.desk.as_ref() {
            // The chain is the desk's to rebuild: the frame side says
            // what size it paints at, the desk reconfigures between its
            // own frames. The format is settled here all the same — the
            // pipelines are built against it, and they live on this side
            // of the hand-off — and it is the pin the desk was handed:
            // the host's format while the surface offers it. (A host
            // format the surface refuses is the warned-about world-fact;
            // the desk falls back to the sRGB twin and its own warning
            // says so.)
            let px = self.pixel_size();
            desk.resize(px.0, px.1);
            self.chain_px = px;
            self.surface_unconfigured = false;
            self.surface_vsync = self.vsync;
            if let Some(format) = self.surface_format
                && self.format != Some(format)
            {
                self.linear_surface = !format.is_srgb();
                self.hdr_frames = Self::float_target(&self.adapter).is_some();
                self.blit_target = None;
                self.set_up_pipelines(format);
                self.format = Some(format);
            }
            if let Some(profile) = self.profile.as_mut() {
                profile.reconfigured(now_millis() - t_chain, "present desk", why);
            }
            return None;
        }
        let pixel_size = self.pixel_size();
        let configured = self.surface.as_ref().and_then(|surface| {
            // A surface and an adapter with no format in common is a fact
            // about the world outside this frame — a panel whose adapter
            // went away, a surface built before its window had a size — and
            // `expect` here would end someone else's application over it.
            // So it is recorded, frames skip, and the next frame asks again.
            let mut config =
                surface.get_default_config(&self.adapter, pixel_size.0, pixel_size.1)?;
            match self.surface_format {
                // A host chose this format when it built its surface: keep it
                // while the chain actually supports it, and say plainly when
                // it does not rather than present a surprise.
                Some(want) => {
                    let formats = surface.get_capabilities(&self.adapter).formats;
                    if formats.contains(&want) {
                        config.format = want;
                    } else {
                        prefer_srgb_format(&mut config, surface, &self.adapter);
                        log::warn!(
                            "host surface format {:?} is not offered by this surface ({:?}); \
                             configuring {:?} instead",
                            want,
                            formats,
                            config.format
                        );
                    }
                }
                // frost's own window: winit's default, upgraded to its sRGB
                // twin where the hardware offers one.
                None => prefer_srgb_format(&mut config, surface, &self.adapter),
            }
            // A guest never holds the host's main thread across a display
            // refresh, whatever the vsync flag says; a windowed app gets the
            // mode its request maps to.
            config.present_mode = present_mode_for(self.window.is_some() && self.vsync);
            if let Some(latency) = self.chain_latency() {
                config.desired_maximum_frame_latency = latency;
            }
            surface.configure(&self.device, &config);
            Some(config)
        });
        let Some(config) = configured else {
            self.surface_unconfigured = true;
            if let Some(profile) = self.profile.as_mut() {
                profile.reconfigured(now_millis() - t_chain, "chain unavailable", why);
            }
            return None;
        };
        self.surface_unconfigured = false;
        // The chain now holds exactly these pixels: the frame renderer reads
        // this to tell a settled surface from a drag in flight (see
        // [`Self::chain_px`]).
        self.chain_px = (config.width, config.height);
        self.surface_vsync = self.vsync;
        // Pipelines depend only on the surface format, not the size, so they
        // are rebuilt only if the format actually changed.
        if self.format != Some(config.format) {
            self.linear_surface = !config.format.is_srgb();
            self.hdr_frames = Self::float_target(&self.adapter).is_some();
            // The offscreen buffer carries the old format: drop it, and
            // the next frame rebuilds it against the new pipelines.
            self.blit_target = None;
            self.set_up_pipelines(config.format);
            self.format = Some(config.format);
        }
        if self.profile.is_some() {
            let took = now_millis() - t_chain;
            let chain = self.chain_summary(&config);
            if let Some(profile) = self.profile.as_mut() {
                profile.reconfigured(took, chain, why);
            }
        }
        Some(config)
    }

    /// How the swap chain reads from the outside, for the profile report:
    /// the size it was configured at, the mode asked for next to the modes
    /// this surface actually offers, the frame latency wgpu was left with,
    /// and the backend. A chain being rebuilt thirty times a second and a
    /// display being waited on at thirty times a second look identical in the
    /// phase lines; the latency and the mode are what tell them apart, and
    /// both default to values this crate never sets.
    fn chain_summary(&self, config: &SurfaceConfiguration) -> String {
        let offered = self
            .surface
            .as_ref()
            .map(|surface| {
                format!(
                    " (offers {:?})",
                    surface.get_capabilities(&self.adapter).present_modes
                )
            })
            .unwrap_or_default();
        format!(
            "chain {}x{} {:?}{offered}, latency {}, {:?}",
            config.width,
            config.height,
            config.present_mode,
            config.desired_maximum_frame_latency,
            self.adapter.get_info().backend,
        )
    }

    /// Take a resize from the platform: the record the aspect correction
    /// waits on, stamped with when the size was last heard.
    ///
    /// Off macOS this no longer defers the chain — the caller adopts the
    /// size and rebuilds for it the same beat (see
    /// [`Self::adopt_live_size`] and [`Self::resize_if_changed`]); what the
    /// record holds is the aspect debt, which only the pause may settle,
    /// and on macOS the whole resize, layout included, because the
    /// platform reports sizes there that belong to no window — a
    /// fullscreen flight reports every frame of its animation as a new
    /// size, and none of them is the window's home until the flight lands
    /// (see [`RESIZE_SETTLE_MS`]).
    fn note_resize(&mut self, size: PhysicalSize<u32>) {
        self.resize_pending
            .note(size.width, size.height, now_millis());
    }

    /// Move the layout to a size the platform reported, right now.
    ///
    /// This is what makes a drag track its pointer: from this beat the app
    /// lays out, animates and draws at the window's live size, and — since
    /// the chain follows the same beat off macOS — that frame reaches the
    /// screen as the window's own pixels, not as a scaled picture of
    /// nearby ones. `pixel_size()` follows the adopted size.
    ///
    /// `size` is the physical client size; the stored size is the logical
    /// one, so `pixel_size()` reproduces the true physical pixels.
    fn adopt_live_size(&mut self, size: PhysicalSize<u32>) {
        let scale = (self.scale as f64).max(0.01);
        self.logical_size = (
            (size.width as f64 / scale).max(1.0).round() as u32,
            (size.height as f64 / scale).max(1.0).round() as u32,
        );
    }

    /// The deferred half of [`Self::note_resize`], asked on every frame: the
    /// aspect lock corrects the request a fixed render-size window is owed,
    /// once the window has been still long enough for the correction to land
    /// on a rectangle nobody is holding. Off macOS the chain and layout
    /// already followed the size when it arrived ([`Self::adopt_live_size`]),
    /// so the rebuild below is usually nothing; it is the settle's own
    /// chance to repair a size no live path took. On macOS this is where
    /// both halves land, after the flight.
    fn apply_pending_resize(&mut self) {
        let Some((width, height)) = self.resize_pending.due(now_millis()) else {
            return;
        };
        // `size` is the physical client size; store the logical size so
        // `pixel_size()` reproduces the true physical pixels.
        let scale = (self.scale as f64).max(0.01);
        self.logical_size = (
            (width as f64 / scale).max(1.0).round() as u32,
            (height as f64 / scale).max(1.0).round() as u32,
        );
        self.resize_if_changed("settle");
        self.snap_aspect(PhysicalSize::new(width, height));
    }

    /// Rebuild the chain unless it already has the pixels the layout asks
    /// for. Windows repeat size messages that change nothing (a snap, a
    /// restore, a correction of their own), and a teardown that fixes
    /// nothing still costs the ~6 ms it takes; the paths that must rebuild
    /// whatever the records say — a format change, the driver's own
    /// `Outdated`, a fresh surface — call [`Self::resize`] for that.
    fn resize_if_changed(&mut self, why: &'static str) {
        if self.chain_px != self.pixel_size() {
            self.resize(why);
        }
    }

    fn resize(&mut self, why: &'static str) {
        let Some(config) = self.reconfigure_surface(why) else {
            return;
        };
        let size = (
            self.logical_size.0,
            self.logical_size.1,
            config.width,
            config.height,
        );
        if size != self.resize_logged {
            self.resize_logged = size;
            log::info!(
                "window resized to {}x{} ({}x{} px)",
                self.logical_size.0,
                self.logical_size.1,
                config.width,
                config.height
            );
        }
    }

    /// The frame rate vsync promises: with vsync on, the refresh rate of
    /// the monitor the window sits on, as winit reports it (unknown on
    /// some displays and in the browser); with vsync off, no expected
    /// rate at all — presentation is uncapped (see `Context::expected_fps`).
    fn refresh_expected_fps(&mut self, window: &Window) {
        self.expected_fps = if self.vsync {
            window
                .current_monitor()
                .and_then(|monitor| monitor.refresh_rate_millihertz())
                .map(|millihertz| millihertz as f32 / 1000.0)
        } else {
            None
        };
    }

    /// Makes the swap chain follow a mid-run vsync flip: `Context::set_vsync`
    /// moves the flag — the process holds a `Context`, not the surface —
    /// and the frame whose process moved it applies the change right after
    /// its present, so the flip lands between frames: this frame goes out
    /// at the old mode, the next at the new one. The `surface_vsync` mirror
    /// makes every other frame a no-op.
    fn apply_vsync_change(&mut self) {
        if self.surface_vsync == self.vsync {
            return;
        }
        // A guest's swap chain is not negotiable: it presents as soon as a
        // frame is rendered, whatever the flag says, because the host's main
        // thread is not frost's to hold across a refresh. The flag still
        // reads back — `Context::set_vsync` is how a process asks, and a
        // process has no idea whose thread it is on — it simply moves no
        // chain here. The mirror follows so this stays a no-op rather than a
        // question asked once per frame.
        if self.window.is_none() {
            self.surface_vsync = self.vsync;
            return;
        }
        // Tear the chain down before building the new one: a whole
        // new surface handle for the same window, so the configure
        // that follows has no swap chain to keep and must create one
        // in the new mode. Reconfiguring the *same* handle over an
        // unchanged size and format is where a composited backend —
        // Windows' WGC above all — has been seen to keep the old
        // chain's cadence alive: the request lands in the config, the
        // presents go on arriving at the old mode, and the flip only
        // takes on the next launch, which is exactly the bug this
        // answers. The old handle goes out of scope with the
        // assignment, releasing its id; only the vsync flip pays this
        // — a resize changes the size and rebuilds on its own.
        if let Some(window) = self.window.clone()
            && let Ok(surface) = self.instance.create_surface(window)
        {
            self.surface = Some(surface);
        }
        if self.reconfigure_surface("vsync").is_some() {
            log::info!(
                "vsync turned {} (present mode {:?})",
                if self.vsync { "on" } else { "off" },
                present_mode_for(self.vsync)
            );
        }
        if let Some(window) = self.window.clone() {
            self.refresh_expected_fps(&window);
            // A fresh chain has no present in flight to wake the event
            // loop with, and a Wait-mode loop would otherwise sit
            // until the next event: one redraw demanded, the new
            // cadence starts on the next frame, not on a mouse move.
            window.request_redraw();
        }
    }

    /// The engine-side aspect lock of fixed render size mode (see
    /// `Config::render_size`): a window dragged to a shape the buffer
    /// does not fill answers with a request for the corrected size, so
    /// the corner slides along the diagonal instead of opening letterbox
    /// bars. winit 0.30 exposes no platform aspect hint (its X11 hint
    /// field exists but nothing fills it, and the other platforms have no
    /// code path at all), so the lock rides on the resize events
    /// themselves: the corrected request re-enters the handler within
    /// tolerance and the loop stops, while a compositor that declines the
    /// request (Wayland may) simply keeps the letterbox the blit already
    /// draws. Maximizing and fullscreen are the user asking for a
    /// specific rectangle (the work area, the whole display), so they go
    /// unfought — the guard is what keeps a Windows borderless-fullscreen
    /// window from answering a size request by resizing itself out of the
    /// monitor rectangle. On the web there is no window to correct: the
    /// browser sizes the canvas and the frame letterboxes inside whatever
    /// shape that gives, so asking for a different rectangle would resize the
    /// page to the frame's wish — the opposite of what the port is for.
    fn snap_aspect(&mut self, size: PhysicalSize<u32>) {
        // `cfg!` rather than `#[cfg]` + `return`, which would leave the rest
        // of the body an unreachable statement and a refused lint run.
        if cfg!(target_arch = "wasm32") {
            return;
        }
        let prev = std::mem::replace(&mut self.last_resized_px, (size.width, size.height));
        let Some(render) = self.render_size else {
            return;
        };
        if !self.resizable {
            // A pinned window keeps the shape it opened with; the guard
            // matters because a fixed-size window can still be resized
            // programmatically, and that should letterbox, not fight.
            return;
        }
        let Some(window) = self.window.as_ref() else {
            return;
        };
        // Maximizing and fullscreen are the user asking for a specific
        // rectangle (the work area, the whole display), so they go
        // unfought: the window keeps the shape it was given and the
        // letterbox the blit draws copes. The guard matters on Windows,
        // where a borderless-fullscreen window answers a size request by
        // actually resizing itself out of the monitor rectangle — the
        // "fullscreen doesn't fill the screen" symptom — while a Wayland
        // compositor simply declines the request.
        if window.is_maximized() || window.fullscreen().is_some() {
            return;
        }
        let (w, h) = (size.width as f64, size.height as f64);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let aspect = render[0] as f64 / render[1] as f64;
        // The correction keeps the axis the user moved: an edge drag
        // adjusts the other dimension along the diagonal, and the
        // dragged one tracks the cursor. With no baseline (the first
        // event) or a balanced corner drag, fit inside the requested
        // rectangle rather than growing past it.
        let dw = size.width.abs_diff(prev.0) as f64;
        let dh = size.height.abs_diff(prev.1) as f64;
        let (w2, h2) = if prev == (0, 0) || (dw - dh).abs() < 2.0 {
            if w / h > aspect {
                (h * aspect, h)
            } else {
                (w, w / aspect)
            }
        } else if dw > dh {
            (w, w / aspect)
        } else {
            (h * aspect, h)
        };
        let (w2, h2) = (w2.round().max(1.0) as u32, h2.round().max(1.0) as u32);
        // Only correct a visibly wrong shape: the corrected request comes
        // back within the tolerance, and the conversation ends.
        if w2.abs_diff(size.width) < 2 && h2.abs_diff(size.height) < 2 {
            return;
        }
        log::debug!("aspect lock: {w}x{h} → {w2}x{h2}");
        // platforms that do; every platform that applies the request
        // (and the ones that only deliver it, or decline it outright,
        // leaving the letterbox to cope) reports through `Resized`,
        // which is where our own state follows.
        self.aspect_pending = Some((w2, h2));
    }

    /// A pipeline's shader text as it stands this frame: the live
    /// text if a watched file has spoken it, the const compiled
    /// into the binary otherwise. The names are the table's in
    /// `crate::shaders`.
    fn wgsl(&self, name: &str) -> &str {
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        if let Some(text) = self.shaders.get(name) {
            return text;
        }
        match name {
            "line" => crate::shaders::LINE_SHADER,
            "polyline" => crate::shaders::POLYLINE_SHADER,
            "circle" => crate::shaders::CIRCLE_SHADER,
            "rectangle" => crate::shaders::RECT_SHADER,
            "shape" => crate::shaders::SHAPE_SHADER,
            "sprite" => crate::shaders::SPRITE_SHADER,
            "particles" => crate::shaders::PARTICLES_SHADER,
            "tilemap" => crate::shaders::TILEMAP_SHADER,
            _ => crate::shaders::BLIT_SHADER,
        }
    }

    /// Creates the shared pipelines. The five whose per-draw state is one
    /// uniform get hand-written layouts, because their uniforms arrive from
    /// the frame's arena by dynamic offset; the rest are derived. The layouts
    /// are dropped as soon as the pipelines exist — a pipeline hands its bind
    /// group layout back to the draws that need it.
    /// The format a frame renders into, when the machine offers one:
    /// `Rgba16Float` if the adapter will take it as a render attachment
    /// *and* let the blit sample it, `None` if not — and then frames go to
    /// the surface itself, which is what they have always done. Asked at
    /// surface configuration (to build the pipelines against the right
    /// target) and again whenever the buffer is built, so both answers come
    /// from the same question.
    /// Whether the frame carries an emissive target. It is the float frame
    /// buffer's own question, asked separately because a machine that clips at
    /// 1.0 on every store has no use for a second output whose useful range
    /// starts above 1.0 — and one more full-resolution texture is not a thing
    /// to hand out for nothing.
    fn emissive_target(adapter: &Adapter) -> Option<TextureFormat> {
        Self::float_target(adapter)
    }

    fn float_target(adapter: &Adapter) -> Option<TextureFormat> {
        let wants = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING;
        let caps = adapter.get_texture_format_features(TextureFormat::Rgba16Float);
        caps.allowed_usages
            .contains(wants)
            .then_some(TextureFormat::Rgba16Float)
    }

    fn set_up_pipelines(&mut self, surface_format: TextureFormat) {
        let device = &self.device;
        // The scene renders into the frame buffer, so every pipeline that
        // draws the scene is built against *that* format; the blit pass is
        // the only one that writes the window, and it alone keeps the
        // surface's format. The two differ exactly when `hdr_frames` is set.
        let format = Self::float_target(&self.adapter).unwrap_or(surface_format);
        // The emissive target rides with the float frame buffer: a second
        // output whose useful range *starts* above 1.0 has nothing to say on a
        // machine that clips at 1.0 on every store, and one more full-res
        // texture is not a thing to hand out for nothing. Same question as
        // `format`, same answer — and `BlitTarget` builds the texture against
        // it, so the pipelines and the pass cannot disagree.
        let emissive = Self::emissive_target(&self.adapter);
        // Remembered for the user programs the frame may meet mid-frame:
        // they must be built against exactly this format and exactly this
        // emissive answer, and last frame's programs were built against
        // whatever the last spell answered — so their pipelines go, here,
        // with the scene's own being rebuilt.
        self.frame_format = Some(format);
        self.frame_emissive = emissive;
        self.custom_pipelines.clear();
        let line_layout = slot_layouts(device, "line pipeline", LINE_UNIFORM_BYTES);
        let polyline_layout = slot_layouts(device, "polyline pipeline", POLYLINE_UNIFORM_BYTES);
        let circle_layout = slot_layouts(device, "circle pipeline", CIRCLE_UNIFORM_BYTES);
        let rect_layout = slot_layouts(device, "rectangle pipeline", RECT_UNIFORM_BYTES);
        let shape_layout = shape_layouts(device, "shape pipeline");

        let line_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("line shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("line"))),
        });
        self.line_pipeline = Some(Self::create_pipeline(
            device,
            &line_module,
            format,
            emissive,
            Some(&line_layout),
            "line pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        let polyline_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("polyline shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("polyline"))),
        });
        self.polyline_pipeline = Some(Self::create_pipeline(
            device,
            &polyline_module,
            format,
            emissive,
            Some(&polyline_layout),
            "polyline pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        let circle_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("circle shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("circle"))),
        });
        self.circle_pipeline = Some(Self::create_pipeline(
            device,
            &circle_module,
            format,
            emissive,
            Some(&circle_layout),
            "circle pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        let rect_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("rectangle shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("rectangle"))),
        });
        self.rect_pipeline = Some(Self::create_pipeline(
            device,
            &rect_module,
            format,
            emissive,
            Some(&rect_layout),
            "rectangle pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        let shape_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("shape shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("shape"))),
        });
        self.shape_pipeline = Some(Self::create_pipeline(
            device,
            &shape_module,
            format,
            emissive,
            Some(&shape_layout),
            "shape pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        let sprite_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("sprite shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("sprite"))),
        });
        // The one pipeline with a hand-written layout, for the arena's
        // dynamic offset. The bind layout is dropped once the pipeline
        // exists — `get_bind_group_layout` hands it back — but the pipeline
        // layout is kept: it is the one a game's user program must be built
        // on, so its bind groups are the sprite's, unchanged.
        let (_sprite_bind_layout, sprite_pipeline_layout) = sprite_layouts(device);
        self.sprite_pipeline = Some(Self::create_pipeline(
            device,
            &sprite_module,
            format,
            emissive,
            Some(&sprite_pipeline_layout),
            "sprite pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));
        // The one variant the renderer carries, because it is the one thing a
        // scene cannot draw without: an authored glow. Same shader, same bind
        // group layout — a glow sprite's bind group is the ordinary sprite's,
        // which is why the two share the texture cache and the bind cache
        // below — and a different answer to how its light lands. Blend states
        // are baked into a pipeline, so opting out of coverage costs a second
        // pipeline rather than a second uniform field.
        self.sprite_additive_pipeline = Some(Self::create_pipeline(
            device,
            &sprite_module,
            format,
            emissive,
            Some(&sprite_pipeline_layout),
            "sprite additive pipeline",
            Some(ADDITIVE_BLEND),
        ));
        self.sprite_pipeline_layout = Some(sprite_pipeline_layout);

        let particles_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("particle shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("particles"))),
        });
        self.particle_pipeline = Some(Self::create_pipeline(
            device,
            &particles_module,
            format,
            emissive,
            None,
            "particle pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        let tilemap_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("tilemap shaders"),
            source: ShaderSource::Wgsl(Cow::Borrowed(self.wgsl("tilemap"))),
        });
        self.tilemap_pipeline = Some(Self::create_pipeline(
            device,
            &tilemap_module,
            format,
            emissive,
            None,
            "tilemap pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        ));

        // The fixed render size stretch: a full-screen sample of the
        // render target onto the surface. It replaces the surface pixel
        // instead of blending onto it — the buffer is the frame, not a
        // layer over it. On a linear surface the same pass carries the
        // gamma encoding the surface's hardware would otherwise do
        // (see `App::linear_surface`), by way of one const substituted
        // into the shader at this exact moment.
        let blit_source = match self.linear_surface {
            false => Cow::Borrowed(self.wgsl("blit")),
            true => Cow::Owned(self.wgsl("blit").replace("/*@gamma@*/false", "true")),
        };
        let blit_module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("blit shaders"),
            source: ShaderSource::Wgsl(blit_source),
        });
        self.blit_pipeline = Some(Self::create_pipeline(
            device,
            &blit_module,
            surface_format,
            // The window holds one image, not two: the emissive target stops
            // at the frame buffer.
            None,
            None,
            "blit pipeline",
            None,
        ));
    }

    /// Builds a render pipeline for a shader with no vertex buffers
    /// (full-screen triangles, or instanced quads generated in the vertex
    /// shader), one bind group at group 0, and a single color target —
    /// blended as `blend` says, or replaced outright when it is `None` (the
    /// fixed-render-size stretch, whose source is the finished frame). Scene
    /// pipelines pass [`wgpu::BlendState::ALPHA_BLENDING`] or
    /// [`ADDITIVE_BLEND`]; the two differ in one clause of one sentence,
    /// and which of them a draw gets is decided by its node's `additive` flag
    /// here rather than by anything the shader says.
    /// Builds a scene pipeline. `emissive` is the frame's emissive target
    /// format, `Some` exactly when the scene shaders are asked for their second
    /// output: a pipeline declaring one target cannot draw into a pass offering
    /// two (measured, not assumed — wgpu rejects the mismatch as an
    /// incompatible-attachment error), so the count and the entry point change
    /// together and the pass has to agree with both.
    fn create_pipeline(
        device: &Device,
        module: &ShaderModule,
        format: TextureFormat,
        emissive: Option<TextureFormat>,
        layout: Option<&PipelineLayout>,
        label: &str,
        blend: Option<wgpu::BlendState>,
    ) -> RenderPipeline {
        let blend_state = blend;
        let mut targets = vec![Some(ColorTargetState {
            format,
            blend: blend_state,
            write_mask: ColorWrites::ALL,
        })];
        if let Some(format) = emissive {
            // Blended on the same terms as the color target, which is what
            // makes the rule the shaders state work: radiance in rgb, coverage
            // in alpha, and a fragment that covers nothing changes nothing.
            targets.push(Some(ColorTargetState {
                format,
                blend: blend_state,
                write_mask: ColorWrites::ALL,
            }));
        }
        device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some(label),
            layout,
            vertex: VertexState {
                module,
                entry_point: Some("vs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(FragmentState {
                module,
                entry_point: Some(if emissive.is_some() {
                    "fs_emissive"
                } else {
                    "fs_main"
                }),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    }

    /// Builds the fixed render size buffer: a texture of exactly `size`
    /// pixels in the surface's own format — so the blit's samples need no
    /// re-encoding — usable as both a render attachment and a sampled
    /// texture, with its bind group pairing the view and a bilinear
    /// sampler. Built once per size change, which for a fixed size means
    /// once (the target survives resizes; only the requested size rebuilds
    /// it), and dropped whenever the surface itself becomes that size.
    /// The stretch pass's bind group: this target's frame view and sampler, its
    /// fit uniform, and the bloom levels. It has exactly one shape,
    /// dormant chain or shallow chain or not, because the weights in the fit
    /// uniform are what decide whether each sample happens — which is why
    /// [`Bloom`] hands over [`MAX_LEVELS`] views always, one black texel
    /// standing in for every slot the preset left empty. Built here rather than
    /// inline because a chain woken mid-run has to rebind its new textures into
    /// the same slot, and two copies of a dozen bindings is how that goes wrong.
    fn blit_bind_group(
        &self,
        view: &TextureView,
        sampler: &Sampler,
        fit_buffer: &Buffer,
        bloom: &Bloom,
    ) -> BindGroup {
        let mut entries = vec![
            BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(view),
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::Sampler(sampler),
            },
            BindGroupEntry {
                binding: 2,
                resource: BindingResource::Buffer(BufferBinding {
                    buffer: fit_buffer,
                    offset: 0,
                    size: None,
                }),
            },
        ];
        // The bloom levels, bound whether or not there is bloom to show, one
        // binding each: the shader's bindings are numbered from this side too.
        entries.extend(bloom.views.iter().enumerate().map(|(i, v)| BindGroupEntry {
            binding: 3 + i as u32,
            resource: BindingResource::TextureView(v),
        }));
        entries.push(BindGroupEntry {
            binding: 3 + crate::backend::bloom::MAX_LEVELS as u32,
            resource: BindingResource::Sampler(&bloom.sampler),
        });
        self.device.create_bind_group(&BindGroupDescriptor {
            label: Some("blit bind group"),
            layout: &self
                .blit_pipeline
                .as_ref()
                .expect("the blit pipeline is built with the surface")
                .get_bind_group_layout(0),
            entries: &entries,
        })
    }

    fn new_blit_target(&mut self, size: [u32; 2]) -> BlitTarget {
        // The same question the pipelines were built against: a buffer in
        // one format with pipelines compiled for another is a validation
        // error on every frame, so the answer must come from one place.
        let format = Self::float_target(&self.adapter).unwrap_or_else(|| {
            self.format
                .expect("a surface is attached before the first frame renders")
        });
        let texture = self.device.create_texture(&TextureDescriptor {
            label: Some("render target"),
            size: Extent3d {
                width: size[0].max(1),
                height: size[1].max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&TextureViewDescriptor::default());
        // The emissive target, on the same condition the pipelines were built
        // with: it exists where the frame buffer can hold a value past 1.0,
        // nowhere else. Sampled usage now costs nothing and is what bloom will
        // need from it later.
        let emissive = Self::emissive_target(&self.adapter).map(|format| {
            let texture = self.device.create_texture(&TextureDescriptor {
                label: Some("emissive target"),
                size: Extent3d {
                    width: size[0].max(1),
                    height: size[1].max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&TextureViewDescriptor::default());
            (texture, view)
        });
        // The chain that turns the emissive target into a glow, sized against
        // this buffer. Built here, not lazily, because its levels are fractions
        // of this extent and a resized buffer is a new buffer: the chain's life
        // is exactly the target's.
        let bloom = Bloom::new(
            &self.device,
            &self.queue,
            format,
            size,
            emissive.as_ref().map(|(_, view)| view),
            self.bloom,
        );
        // The user's upscaling choice (`Config::blit_filter`), applied to
        // both axes: bilinear smooths the stretch, nearest keeps texels
        // whole for the pixel-art look.
        let filter_mode = match self.blit_filter {
            SpriteFilter::Linear => FilterMode::Linear,
            SpriteFilter::Nearest => FilterMode::Nearest,
        };
        let label = format!("blit sampler ({:?})", self.blit_filter);
        let sampler = self.device.create_sampler(&SamplerDescriptor {
            label: Some(&label),
            mag_filter: filter_mode,
            min_filter: filter_mode,
            ..Default::default()
        });
        // The letterbox fit uniform, seeded to fill the window; `render`
        // rewrites it every frame. A zero-initialized buffer would draw the
        // quad at zero size, so the (1, 1) seed matters for the first
        // frame if it ever ran before the per-frame write.
        let fit_buffer = self.device.create_buffer(&BufferDescriptor {
            label: Some("blit fit"),
            size: 64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(
            &fit_buffer,
            0,
            &fit_bytes(
                (1.0, 1.0),
                [0.0; crate::backend::bloom::MAX_LEVELS],
                self.tone_map,
            ),
        );
        // A fixed render size is a fact about the application, worth saying
        // once at an `info`. A buffer that exists because the shaders' frame
        // is not the chain's size — a drag in flight, an HDR surface — is
        // routine housekeeping, and a drag would rebuild one at every step
        // of itself.
        let message = format!(
            "frames render to a {}x{} buffer, stretched to the window with {:?} sampling",
            size[0], size[1], self.blit_filter
        );
        if self.render_size.is_some() {
            log::info!("fixed render size: {message}");
        } else {
            log::debug!("{message}");
        }
        let bind_group = self.blit_bind_group(&view, &sampler, &fit_buffer, &bloom);
        BlitTarget {
            size,
            filter: self.blit_filter,
            _texture: texture,
            view,
            emissive,
            bloom,
            format,
            sampler,
            fit_buffer,
            bind_group,
        }
    }

    /// Creates the sprite's texture, view and sampler for one image.
    ///
    /// The pixels arrive as tightly packed RGBA8 bytes (one per texel), and
    /// [`pad_rows`] gives them the row pitch every texture copy is required
    /// to carry — a multiple of 256, which a 966-texel-wide ant is not, and
    /// which wgpu-core never asks for. One `write_texture` either way. The
    /// texture is created in
    /// `Rgba8UnormSrgb` so the sample lands in linear space and the
    /// sRGB blending state produces the same colors the file was authored
    /// in. The texture itself is kept alive by the view: `TextureView`
    /// holds a reference to its texture, so storing the view in
    /// `sprite_resources` is enough.
    fn sprite_texture(&self, data: &[u8], size: [f32; 2]) -> TextureView {
        let width = (size[0] as u32).max(1);
        let height = (size[1] as u32).max(1);
        let texture = self.device.create_texture(&TextureDescriptor {
            label: Some("sprite texture"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8UnormSrgb,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&TextureViewDescriptor::default());
        // The file's rows are tight; a texture copy's are not. Padding here
        // rather than refusing the upload is the difference between a game
        // that draws and one that draws noise, and on the native backends
        // the padding is dead weight the browser would never have asked for
        // — [`pad_rows`] borrows the bytes when the pitch already fits, so
        // an ant-sized atlas pays one copy at load and a 1024-wide one pays
        // nothing.
        let (pixels, pitch) = pad_rows(data, width, height, 4);
        self.queue.write_texture(
            TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            &pixels,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(height),
            },
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        view
    }

    /// The sampler a draw's filter picks: one of the two built once at
    /// startup, so a texture shared across filters stays shared.
    fn sampler_for(&self, filter: SpriteFilter) -> Sampler {
        match filter {
            SpriteFilter::Linear => self.sampler_linear.clone(),
            SpriteFilter::Nearest => self.sampler_nearest.clone(),
        }
    }

    /// Evicts a stale entry from the sprite texture cache, and the cached
    /// bind groups that bind it: two live buffers can never share an address,
    /// so a cache entry at the same pointer with a different generation
    /// belongs to a freed buffer whose address the new one has recycled, and
    /// its texture is dead weight.
    ///
    /// The bind groups are not an optional second sweep. A bind group keeps
    /// the texture it binds alive, so a cached group for an image that is gone
    /// would hold its texture — and the arena behind it — for the rest of the
    /// run. A demo that hands the engine a fresh image every frame, as the
    /// diagnostics overlay does, grows both caches one entry per frame
    /// otherwise; the eviction is what bounds them by the images in play.
    fn evict_recycled_buffer(&mut self, key: (u64, u64)) {
        if let Some(stale) = self
            .sprite_resources
            .iter()
            .find(|(k, _)| k.0 == key.0)
            .map(|(k, _)| *k)
        {
            self.sprite_resources.remove(&stale);
            self.sprite_binds.retain(|bind, _| bind.0 != stale.0);
        }
    }

    /// Creates the per-draw buffers and bind group for one particle batch:
    /// the batch's uniform (the surface size, the base color, and the shape
    /// kind and aspect) at binding 0, the packed per-particle instance data
    /// as a storage buffer read by the vertex stage at binding 1, the
    /// sampled texture and sampler — the batch's image for a sprite batch,
    /// the 1x1 placeholder for the SDF kinds — at bindings 2 and 3, the
    /// frame's light field at binding 4, and the frame's occluder field at
    /// binding 5.
    ///
    /// This batch is the frame's remaining per-draw allocation, and deliberately
    /// so: what a batch passes is a storage buffer of instance data — one record
    /// per particle, a different length every frame — and the arena that carries
    /// every *uniform* in the frame has nothing to do with it.
    // The bind-group entries are deliberately flat: each takes the
    // per-draw resources it binds, and the frame fields grow with the
    // lighting features.
    #[allow(clippy::too_many_arguments)]
    fn particle_uniform(
        &self,
        pipeline: &RenderPipeline,
        data: &[u8],
        uniform_data: &[u8],
        view: &TextureView,
        sampler: &Sampler,
        field_buffer: &Buffer,
        occluder_buffer: &Buffer,
    ) -> (Buffer, Buffer, BindGroup) {
        let device = &self.device;
        let uniform_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("particle uniform buffer"),
            size: uniform_data.len() as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&uniform_buffer, 0, uniform_data);
        let instance_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("particle instance buffer"),
            size: data.len() as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&instance_buffer, 0, data);
        let layout = pipeline.get_bind_group_layout(0);
        let bind_group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("particle bind group"),
            layout: &layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: &uniform_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: &instance_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(view),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Sampler(sampler),
                },
                BindGroupEntry {
                    binding: 4,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: field_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 5,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: occluder_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
            ],
        });
        (uniform_buffer, instance_buffer, bind_group)
    }

    /// Creates the uniform buffer (batch tint and surface size), the
    /// instance buffer (three `vec4`s per tile), and the four-entry bind
    /// group (uniform, instances, atlas view, sampler) for one tile-map
    /// draw call. Like the particle batch, this is one of the frame's two
    /// remaining per-draw allocations: three `vec4`s per tile ride a storage
    /// buffer, which is where the batch's bytes actually are. And, unlike the
    /// particle batch, the tile map is never lit, so no light fields join the
    /// group.
    #[allow(clippy::too_many_arguments)] // fields ride every lit pipeline alike
    fn tilemap_uniform(
        &self,
        pipeline: &RenderPipeline,
        data: &[u8],
        uniform_data: &[u8],
        view: &TextureView,
        sampler: &Sampler,
        field_buffer: &Buffer,
        occluder_buffer: &Buffer,
    ) -> (Buffer, Buffer, BindGroup) {
        let device = &self.device;
        let uniform_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("tilemap uniform buffer"),
            size: uniform_data.len() as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&uniform_buffer, 0, uniform_data);
        let instance_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("tilemap instance buffer"),
            size: data.len() as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&instance_buffer, 0, data);
        let layout = pipeline.get_bind_group_layout(0);
        let bind_group = device.create_bind_group(&BindGroupDescriptor {
            label: Some("tilemap bind group"),
            layout: &layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: &uniform_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: &instance_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(view),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Sampler(sampler),
                },
                BindGroupEntry {
                    binding: 4,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: field_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 5,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: occluder_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
            ],
        });
        (uniform_buffer, instance_buffer, bind_group)
    }

    /// The bind group for one pipeline whose per-draw state is one uniform: a
    /// window of the arena as wide as that pipeline's uniform, plus — for the
    /// shape pipeline, which lights itself — the frame's two fields.
    ///
    /// One per pipeline, built on the frame's first draw that needs it and kept
    /// for every draw after, and for the frames after: the arena, the fields and
    /// the layout all outlive a frame, and what changes per draw is the dynamic
    /// offset, which is a u32 rather than an allocation. A frame of two hundred
    /// chart segments builds this once. Cleared when the arena or a field buffer
    /// is rebuilt, because those are the buffers it holds.
    ///
    /// `label` is the pipeline's own label, which is what the cache keys on: one
    /// pipeline, one group, no key to keep in step with anything.
    #[allow(clippy::too_many_arguments)]
    fn slot_bind_group(
        &mut self,
        label: &'static str,
        pipeline: &RenderPipeline,
        uniform: u64,
        fields: bool,
        field_buffer: &Buffer,
        occluder_buffer: &Buffer,
    ) -> BindGroup {
        if let Some(bind_group) = self.prim_binds.get(label) {
            return bind_group.clone();
        }
        let layout = pipeline.get_bind_group_layout(0);
        let arena = self
            .uniform_arena
            .clone()
            .expect("a frame that draws primitives built the arena before the pass");
        // A zero-byte uniform would bind no window at all, and the draw would
        // then read the arena from its offset to its end.
        debug_assert!(uniform > 0, "{label} has no uniform to bind");
        let window = BindGroupEntry {
            binding: 0,
            // One run of the arena, not the arena: a dynamic offset slides
            // the *bound window*, so a group that bound the whole buffer
            // could only ever be offset by zero.
            resource: BindingResource::Buffer(BufferBinding {
                buffer: &arena,
                offset: 0,
                size: NonZeroU64::new(uniform),
            }),
        };
        let bind_group = if fields {
            self.device.create_bind_group(&BindGroupDescriptor {
                label: Some(label),
                layout: &layout,
                entries: &[
                    window,
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: field_buffer,
                            offset: 0,
                            size: None,
                        }),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: occluder_buffer,
                            offset: 0,
                            size: None,
                        }),
                    },
                ],
            })
        } else {
            self.device.create_bind_group(&BindGroupDescriptor {
                label: Some(label),
                layout: &layout,
                entries: &[window],
            })
        };
        self.prim_binds.insert(label, bind_group.clone());
        bind_group
    }

    /// The pipeline for one game-authored program: the shared lighting
    /// vocabulary, then the game's source — assembled the way the engine
    /// assembles its own lit kinds — compiled on the device and built over
    /// the sprite pipeline's very bind group layout, so the sprite's arena
    /// uniform, texture, sampler, and both light fields bind exactly as
    /// they do for the engine's own sprites, and a sprite bind group
    /// cached for the ordinary pipeline serves the custom one unchanged.
    /// Built at first sight of the source and kept until the frame's
    /// format changes; a source that fails to compile is the driver's
    /// complaint to hear — which is what [`crate::validate_wgsl`] is for.
    fn custom_pipeline(&mut self, source: &Arc<str>) -> Option<RenderPipeline> {
        if let Some(pipeline) = self.custom_pipelines.get(source.as_ref()) {
            return Some(pipeline.clone());
        }
        let format = self.frame_format?;
        let emissive = self.frame_emissive;
        let layout = self.sprite_pipeline_layout.clone()?;
        let module = self.device.create_shader_module(ShaderModuleDescriptor {
            label: Some("user program"),
            source: ShaderSource::Wgsl(
                format!("{}\n{source}", crate::shaders::LIGHTING_WGSL).into(),
            ),
        });
        let pipeline = Self::create_pipeline(
            &self.device,
            &module,
            format,
            emissive,
            Some(&layout),
            "user pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );
        self.custom_pipelines
            .insert(source.clone(), pipeline.clone());
        Some(pipeline)
    }

    /// The bind group for one sprite image at one sampling filter: the
    /// arena's 96-byte window, the image, the sampler, and the frame's two
    /// fields.
    ///
    /// One per image per filter, built on the frame's first draw that needs
    /// it and kept for the ones after — and across frames, since nothing in
    /// the group changes between them. A frame of two hundred glyph quads off
    /// one atlas builds this once; what stays per-draw is the dynamic offset
    /// that slides the uniform window, which is a u32 and not an allocation.
    /// The group is dropped when the arena or a field buffer is rebuilt,
    /// because those are the buffers it holds.
    #[allow(clippy::too_many_arguments)]
    fn sprite_bind_group(
        &mut self,
        pipeline: &RenderPipeline,
        texture: (u64, u64),
        linear: bool,
        view: &TextureView,
        sampler: &Sampler,
        field_buffer: &Buffer,
        occluder_buffer: &Buffer,
    ) -> BindGroup {
        let key = (texture.0, texture.1, linear);
        if let Some(bind_group) = self.sprite_binds.get(&key) {
            return bind_group.clone();
        }
        let layout = pipeline.get_bind_group_layout(0);
        let arena = self
            .uniform_arena
            .clone()
            .expect("a frame that draws sprites built the arena before the pass");
        let bind_group = self.device.create_bind_group(&BindGroupDescriptor {
            label: Some("sprite bind"),
            layout: &layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    // One slot of the arena, not the arena: a dynamic offset
                    // slides the *bound window*, so a group that bound the
                    // whole buffer could only ever be offset by zero.
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: &arena,
                        offset: 0,
                        size: NonZeroU64::new(SPRITE_UNIFORM_BYTES),
                    }),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(view),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::Sampler(sampler),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: field_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 4,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: occluder_buffer,
                        offset: 0,
                        size: None,
                    }),
                },
            ],
        });
        self.sprite_binds.insert(key, bind_group.clone());
        bind_group
    }

    /// The frame's light field buffer, grown to hold the header plus
    /// `count` light records when the buffer is still too small. The
    /// buffer only ever grows: its size is the peak light count so far
    /// (floored at the WGSL minimum binding size), and lighter frames
    /// reuse the bigger buffer, writing a shorter slice.
    fn field_buffer_for(&mut self, count: u32) -> Buffer {
        let size = light_field_buffer_size(count);
        if size > self.field_buffer.size() {
            self.field_buffer = self.device.create_buffer(&BufferDescriptor {
                label: Some("light field buffer"),
                size,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            // The cached bind groups bind the buffer that was just replaced;
            // they go with it and are rebuilt on the next draw.
            self.sprite_binds.clear();
            self.prim_binds.clear();
        }
        self.field_buffer.clone()
    }

    /// The frame's occluder field buffer, grown to hold this frame's
    /// packed bytes when the buffer is still too small. The packer's
    /// output is the ground truth — per-light blocks, duplicated records
    /// and polygon planes all vary — so the size follows `bytes`, floored
    /// at the WGSL minimum binding size. Same grow-only rationale as
    /// [`Frost::field_buffer_for`].
    fn occluder_buffer_for(&mut self, bytes: usize) -> Buffer {
        let size = (bytes.max(OCCLUDER_FIELD_BUFFER_MIN)) as u64;
        if size > self.occluder_buffer.size() {
            self.occluder_buffer = self.device.create_buffer(&BufferDescriptor {
                label: Some("occluder field buffer"),
                size,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            // As in [`Frost::field_buffer_for`]: the cached bind groups hold
            // the buffer that was just replaced.
            self.sprite_binds.clear();
            self.prim_binds.clear();
        }
        self.occluder_buffer.clone()
    }

    fn render(&mut self) {
        // A frame that never reaches its submission — no surface, a
        // texture mid-flight, a size mid-collapse — drew nothing, and its
        // cost is zero. `frame_processing_ms` keeps the previous frame's
        // value for the next frame's `Context`; this field answers only
        // for the frame that just ran.
        self.frame_cpu_ms = 0.0;
        // Truth before events. winit's configure dedup drops a
        // compositor configure that matches a wish we already sent
        // through `request_inner_size` (source: `new_size !=
        // self.inner_size()`), so a `Resized` event is not owed to
        // us for every real move — yet the window HAS moved, and the
        // frame about to be drawn must be the new size's. Every frame
        // therefore starts by checking the window's reported size
        // against the layout's belief and adopting on disagreement (on
        // macOS, where the layout waits for the settle, landing the
        // chain too); events stay the fast path, the loop stops
        // trusting them alone.
        // The shader tier, first among equals: one poll per frame —
        // ten stats — before the surface is even asked, so a saved
        // shader lands whether or not a window is compositing. A
        // passing batch rebuilds the pipelines next frame; the
        // game's state, buffers, and textures carry across untouched.
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        if self.shaders.poll() {
            self.format = None;
        }
        if let Some(window) = self.window.clone() {
            if let Some((w2, h2)) = self.aspect_pending.take() {
                let _ = window.request_inner_size(PhysicalSize::new(w2, h2));
            }
            let size = window.inner_size();
            if size.width > 0 && size.height > 0 {
                let scale = (self.scale as f64).max(0.01);
                let logical = (
                    (size.width as f64 / scale).max(1.0).round() as u32,
                    (size.height as f64 / scale).max(1.0).round() as u32,
                );
                if logical != self.logical_size && self.surface.is_some() {
                    // A size pump that drew the drag's next size runs
                    // ahead of the rectangle by design: the message
                    // asking for that size has not applied it yet, so
                    // the rectangle this check can read is the one the
                    // window is leaving, not the one it is taking. The
                    // records match the pump's own last answer — leave
                    // them; the `Resized` that follows confirms them.
                    #[cfg(windows)]
                    let ahead = self.pump_px == Some(self.pixel_size());
                    #[cfg(not(windows))]
                    let ahead = false;
                    if ahead {
                        // Nothing to correct, and nothing to note: the
                        // size the pump is drawing for is already the
                        // pending one as far as any settle cares.
                    } else {
                        // The window is somewhere its records never heard of,
                        // and both halves of the engine follow it on this beat
                        // wherever the platform is: off macOS this check is a
                        // dropped event repaired (the note below is only the
                        // aspect debt the pause settles), and on macOS it is
                        // the landing of a flight whose sizes waited.
                        self.logical_size = logical;
                        #[cfg(target_os = "macos")]
                        self.resize("landing");
                        #[cfg(not(target_os = "macos"))]
                        {
                            self.resize_if_changed("landing");
                            self.resize_pending
                                .note(size.width, size.height, now_millis());
                        }
                    }
                }
            }
        }
        // A chain that has never configured is asked again every frame: a
        // compositor that came back, a surface handed over before its
        // window had a size. Once one configures, the guard in
        // `acquire_frame` opens and the frames resume on their own. A
        // desk's chain configures itself on the desk's thread; the frame
        // side has nothing to wait for and no guard applies.
        if self.surface_unconfigured && self.desk.is_none() {
            self.reconfigure_surface("unconfigured");
        }
        let t_acquire = now_millis();
        let desk_mode = self.desk.is_some();
        if desk_mode && self.desk.as_ref().is_some_and(desk::Desk::quiesced) {
            // The desk is rebuilding the chain and asked for a quiet
            // device: a beat that lands mid-rebuild is dropped exactly
            // like a beat whose acquire came back empty, and the next
            // one submits again once the stand-down ends.
            return;
        }
        let output = if desk_mode {
            // No acquire: the frame will draw into the offscreen buffer
            // and the desk will carry it to the display, paying the
            // wait for admission on the desk's thread rather than here.
            None
        } else {
            let (output, reconfigure) = self.acquire_frame();
            // A texture in hand is the surface's current output, and wgpu
            // lets the chain be neither reconfigured nor asked again while
            // it lives — the validation error it answers with is a panic
            // here, in whoever's thread the frame runs in. So a suboptimal
            // texture is put back before the chain is reconfigured, and a
            // fresh one is taken from the chain that now matches the
            // window; the frame is drawn with that rather than lost.
            let mut output = output;
            if reconfigure {
                drop(output.take());
                self.resize("suboptimal");
                output = self.acquire_frame().0;
            }
            output
        };
        if output.is_none() && !desk_mode {
            return;
        }
        self.note_phase(Phase::Acquire, t_acquire);
        log::trace!("render: acquired surface texture, submitting frame");
        // The frame's processing probe: the engine's CPU time for this
        // frame, from here (the acquire is done — it may have waited on the
        // display's back buffer, and that wait is not processing) to the
        // queue submission below. The present handoff is display time.
        let t0 = now_millis();

        // Let the user update the scene and draw this frame, in their
        // coordinate system: the window's logical pixels at the display's
        // scale factor — or, in fixed render size mode (`Config::render_size`),
        // the render buffer's pixels one-for-one, the stretch pass carrying
        // them to whatever the window is.
        //
        // Three sizes matter from here. `live_px` is what the window is
        // now, the layout having just adopted it; `surface_px` is what the
        // chain is configured at — off macOS the chain follows the window
        // every step, so they agree except for the beat between a
        // `ScaleFactorChanged` and its configure, and on macOS during the
        // flight of a fullscreen move (see [`RESIZE_SETTLE_MS`]); and
        // `buffer_px` is what the shaders will write this frame — the
        // window's own pixels, unless a fixed render size has that role.
        // Whenever buffer and chain do disagree, the blit pass below carries
        // the frame onto the chain and the compositor scales it, which is
        // the same rescaling the compositor performs on any window caught
        // mid-flight (see [`Self::chain_px`]).
        let live_px = self.pixel_size();
        let surface_px = self.chain_px;
        let buffer_px = self.render_size.unwrap_or([live_px.0, live_px.1]);
        let (user_size, user_scale) = match self.render_size {
            Some([w, h]) => ((w, h), 1.0f32),
            None => (self.logical_size, self.scale),
        };
        // The fraction of the picture the render fills once its aspect is
        // preserved: (1, 1) unless fixed render size mode meets a window of
        // a different shape, in which case the content is letterboxed and
        // both the cursor mapping and the blit pass account for it. Weighed
        // against the window's *live* pixels: the blit scales its quad on
        // the chain, the chain covers the window, and the product is a
        // letterbox that reads right on screen however stale the chain
        // under it has become.
        let fit = content_fit(self.render_size, live_px);
        let mut canvas = Canvas::new(user_size, user_scale);
        let now = now_millis();
        let dt = self
            .last_millis
            .map(|last| ((now - last).max(0.0) / 1000.0).min(1.0) as f32)
            .unwrap_or(0.0);
        self.last_millis = Some(now);
        // Flip the cursor from window pixels (upper-left, y-down, physical)
        // to user coordinates (origin at the window's center, y up): the
        // window-to-user ratio maps the density away in the default mode
        // (1/scale) and the window-to-buffer ratio in fixed render size
        // mode, and one formula covers both. Dividing by the letterbox fit
        // maps the cursor across the content rectangle, not the whole
        // window, so a pointer over a bar reads past the play edge. The
        // divisor is the window's *live* pixels, not the chain's: the
        // pointer is on the window, and during a drag — when the chain
        // lags — only the window's size says where on the screen a pixel
        // the cursor sits on actually is.
        let mouse = self.mouse.map(|[mx, my]| {
            [
                (mx - live_px.0 as f32 / 2.0) * user_size.0 as f32 / (live_px.0 as f32 * fit.0),
                (live_px.1 as f32 / 2.0 - my) * user_size.1 as f32 / (live_px.1 as f32 * fit.1),
            ]
        });
        let process = &mut self.process;
        let scene = &mut self.scene;
        let keys = &self.keys;
        let typed = &self.typed;
        let mouse_buttons = &self.mouse_buttons;
        let gilrs = self.gilrs.as_ref();
        let t_process = now_millis();
        {
            let mut ctx = Context {
                canvas: &mut canvas,
                scene,
                keys,
                typed,
                blit_filter: &mut self.blit_filter,
                vsync: &mut self.vsync,
                render_size: &mut self.render_size,
                bloom: &mut self.bloom,
                tone_map: &mut self.tone_map,
                // The window is attached before the first frame renders, so
                // this is `Some` for every frame the process sees; the
                // `Option` is the type the field has before attach.
                window: self.window.as_deref(),
                expected_fps: self.expected_fps,
                mouse,
                mouse_buttons,
                gilrs,
                frame_processing_ms: self.frame_processing_ms,
                frame_draw_calls: self.frame_draw_calls,
                frame_diagnostic_draw_calls: self.frame_diagnostic_draw_calls,
                mouse_wheel: self.mouse_wheel,
                exit: &mut self.exit_requested,
                keys_frozen: &mut self.keys_frozen,
                close_requested: self.close_request,
            };
            process.process(&mut ctx, dt);
        }
        self.note_phase(Phase::Process, t_process);
        let t_visit = now_millis();
        // The wheel delta belongs to this frame only: reset the accumulator
        // so a frame that never reads it discards the delta rather than
        // leaking it into the next.
        self.mouse_wheel = 0.0;
        // The close request belongs to the frame that just ran: what
        // the process did not ask about is done asking.
        self.close_request = false;
        // The user's process ran; now update the scene tree itself: every
        // node's `Node::process`, children before their parent.
        self.scene.visit();
        self.note_phase(Phase::Visit, t_visit);
        let t_list = now_millis();
        // The scene was just updated; draw it into the frame's draw list.
        canvas.draw_scene(&self.scene);
        self.note_phase(Phase::DrawList, t_list);
        let t_text = now_millis();
        // Expand the text into per-glyph sprite quads before the sort, so
        // each glyph keeps its node's position in the paint order.
        canvas.expand_text(&mut self.text);
        // An atlas that packed new glyphs this frame replaced its pixel
        // buffer, so the texture keyed to the old buffer is stale: drop it
        // before the sprite draws, so the fresh buffer uploads and a
        // recycled address can never serve the old texture.
        for atlas in self.text.atlases.values_mut() {
            if let Some(stale) = atlas.take_stale_key() {
                self.sprite_resources.remove(&stale);
                // And the bind groups that bind the old texture, for the same
                // reason as in [`Frost::evict_recycled_buffer`].
                self.sprite_binds.retain(|bind, _| bind.0 != stale.0);
            }
        }

        // Paint order: the draw groups (the base group and the scene's
        // layers) by ascending layer order, higher order on top; within each
        // group, ascending z, lower z behind. The sorts are stable, so
        // draws with equal keys keep call order and the last drawn is on
        // top.
        self.note_phase(Phase::Text, t_text);
        let t_pack = now_millis();
        let draws = canvas.paint_order();

        // The frame's light field: the scene's lights packed in call order
        // with the scene's ambient. The field buffer is grow-only — it is
        // re-created only when this frame's light count beats the peak it
        // was last sized for.
        let field = pack_light_field(&draws, self.scene.ambient);
        let field_buffer = self.field_buffer_for(field.count);
        self.queue.write_buffer(&field_buffer, 0, &field.data);

        // The frame's occluder field: the flagged rectangle shapes packed in
        // call order, then the occluders the app declared this frame with
        // `Canvas::occluder`, cut into per-light blocks culled against the
        // user-space window — the same pixel space the shaders ray through
        // and the occluders were declared in. Same grow-only buffer as the
        // light field, sized by the packed bytes.
        let occluders = pack_occluder_field(
            &draws,
            &canvas.occluders,
            [user_size.0 as f32, user_size.1 as f32],
        );
        let occluder_buffer = self.occluder_buffer_for(occluders.data.len());
        self.queue
            .write_buffer(&occluder_buffer, 0, &occluders.data);

        // The frame's uniforms: one walk, one buffer, one upload.
        //
        // Every draw that has a uniform gets a run of the arena — its own
        // bytes, starting on the device's uniform-offset alignment, as wide as
        // that pipeline's uniform struct — plus the byte offset of its run,
        // recorded by position in the draw list so the draw can reach it with
        // nothing but its index. The offsets are data computed once here
        // rather than arithmetic repeated in the pass below, because the runs
        // are not one size: a polyline's uniform is sixty-five times a
        // rectangle's, and a fixed slot would carry two kilobytes for every
        // other draw in the frame to serve the one that needs them.
        //
        // The bytes come from [`uniform_bytes`], the one place that knows how
        // a draw becomes bytes; the arms below bind and draw, and nothing
        // else. A draw that is skipped — culled by the scissor, or collapsed
        // by a degenerate transform — keeps a run nobody reads.
        let stride = self.arena_stride;
        let mut staging = std::mem::take(&mut self.arena_staging);
        staging.clear();
        let mut offsets = std::mem::take(&mut self.arena_offsets);
        offsets.clear();
        for draw in draws.iter() {
            if let Some(bytes) = uniform_bytes(draw) {
                let at = (staging.len() as u64).next_multiple_of(stride);
                staging.resize(at as usize, 0);
                staging.extend_from_slice(&bytes);
                offsets.push(at as u32);
            } else {
                // No uniform to find: the draw carries its own parameters some
                // other way, or is not drawn at all.
                offsets.push(0);
            }
        }
        if !staging.is_empty() {
            let arena = match &self.uniform_arena {
                Some(buffer) if buffer.size() >= staging.len() as u64 => buffer.clone(),
                _ => {
                    let buffer = self.device.create_buffer(&BufferDescriptor {
                        label: Some("uniform arena"),
                        size: (staging.len() as u64).next_multiple_of(stride),
                        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    self.uniform_arena = Some(buffer.clone());
                    // The cached bind groups bind the arena that just went
                    // away; they are built again on the next draw.
                    self.sprite_binds.clear();
                    self.prim_binds.clear();
                    buffer
                }
            };
            // One upload for the frame. Every `write_buffer` copy lands before
            // any draw executes — the fact the engine used to answer with a
            // buffer per draw — and the runs are what makes it a fact worth
            // living with: a draw can only ever be pointed at its own bytes.
            self.queue.write_buffer(&arena, 0, &staging);
        }
        self.arena_staging = staging;
        self.arena_offsets = offsets;

        // The frame's destination: the swapchain texture — or, in fixed
        // render size mode when the surface is not already exactly that
        // size, the offscreen buffer the blit pass stretches over the
        // window afterwards. A surface that already matches the render
        // size needs neither buffer nor pass. The target is taken out of
        // `self` for the frame — the draw loop needs `&mut self` — and
        // stored back after the blit. (This runs before the pipeline
        // borrows below for the same reason: building it needs `&mut self`.)
        let surface_view = output.as_ref().map(|output| {
            output
                .texture
                .create_view(&TextureViewDescriptor::default())
        });
        // A desk frame is always parked in the offscreen buffer: the desk
        // carries it from there, so the frame side never needs the chain's
        // texture, and the desk's own blit — the same pipeline this pass
        // uses — writes it down at whatever size the chain ends up with.
        let mut target = if desk_mode || buffer_px != [surface_px.0, surface_px.1] {
            // The frame was not written at the chain's size: either a fixed
            // render size drew at its own extent, or a drag is in flight and
            // it drew at the window's live one. Either way the frame is
            // parked in the offscreen buffer and the blit pass carries it
            // to the chain. A cached target serves only while size and
            // filter match; a runtime filter flip rebuilds the sampler once,
            // on the frame that flips (or the next one that stretches), and
            // a drag outgrowing its buffer rebuilds it on each step — at a
            // texture creation's cost, not a swap chain's.
            let cached = self
                .blit_target
                .take()
                .filter(|t| t.size == buffer_px && t.filter == self.blit_filter);
            match cached {
                Some(t) => Some(t),
                None => Some(self.new_blit_target(buffer_px)),
            }
        } else if self.linear_surface || self.hdr_frames {
            // A surface that cannot hold the frame as the shaders wrote it
            // gets the frame carried to it: a linear surface has no hardware
            // encoding, so the gamma pass supplies one, and an 8-bit surface
            // cannot hold what the lights summed past 1.0. Either way the
            // frame is parked in the offscreen buffer, at the window's own
            // size, and the blit pass writes it down. (The buffer is built
            // lazily below when no render size asked for one.)
            let size = [surface_px.0, surface_px.1];
            let cached = self
                .blit_target
                .take()
                .filter(|t| t.size == size && t.filter == self.blit_filter);
            match cached {
                Some(t) => Some(t),
                None => Some(self.new_blit_target(size)),
            }
        } else {
            self.blit_target = None;
            None
        };
        // The look knobs are live, and both land on the frame that asked for
        // them: `Context::set_bloom` and `Context::set_tone_map` write these
        // two floats, the stretch pass reads them out of its uniform every
        // frame, and neither needed a pipeline to be rebuilt to get here.
        //
        // Bloom is the one with a cost attached. An app that started without a
        // glow and asks for one mid-scene wakes the chain here, on the frame
        // that asked — the alternative is a frame that quietly draws no glow
        // while waiting for someone else to notice. A chain whose frame buffer
        // clips at 1.0 has nothing to read and stays asleep whatever the
        // strength says; that is `can_bloom`, not this branch's problem.
        if let Some(t) = target.as_mut() {
            t.bloom.set_strength(self.bloom);
            if t.bloom.needs_building() {
                // `needs_building` means `can_bloom`, and `can_bloom` came from
                // this same option being `Some`, so there is no `None` case
                // here in practice — and the frame that found one anyway should
                // still be drawn, just without the glow it cannot have.
                if let Some(view) = t.emissive.as_ref().map(|(_, view)| view.clone()) {
                    let (format, size) = (t.format, t.size);
                    t.bloom
                        .build(&self.device, &self.queue, format, size, &view);
                    // Worth a line in the log: this frame is carrying something
                    // no other frame carries, and an app that wonders at the one
                    // slow frame on the moment it asks for a glow should not have
                    // to know there are chains in here to find it.
                    log::info!("bloom chain built for a {0}x{1} frame", size[0], size[1]);
                    t.bind_group =
                        self.blit_bind_group(&t.view, &t.sampler, &t.fit_buffer, &t.bloom);
                }
            }
        }
        let frame_area = match &target {
            Some(t) => [t.size[0], t.size[1]],
            // Without a buffer there is only ever the acquired texture to
            // draw on, and it is the chain's own size — which is what
            // `surface_px` says. A desk frame always has its buffer.
            None => [surface_px.0, surface_px.1],
        };
        let view = match (&target, &surface_view) {
            (Some(t), _) => &t.view,
            (None, Some(surface_view)) => surface_view,
            // Neither buffer nor texture: no frame takes this path — the
            // guard after the acquire turned frames without a texture
            // away, and a desk frame always has its buffer.
            (None, None) => return,
        };
        // The scene's second attachment, when the frame buffer has one. It is
        // cleared to black rather than to the frame's clear color: nothing
        // emits a background, and the clear color is a color, not a light.
        let emissive_attachment =
            target
                .as_ref()
                .and_then(|t| t.emissive.as_ref())
                .map(|(_, view)| RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: StoreOp::Store,
                    },
                });
        let two_attachments = emissive_attachment.is_some();

        let (
            Some(line_pipeline),
            Some(polyline_pipeline),
            Some(circle_pipeline),
            Some(rect_pipeline),
            Some(shape_pipeline),
            Some(sprite_pipeline),
            Some(sprite_additive_pipeline),
            Some(particle_pipeline),
            Some(tilemap_pipeline),
        ) = (
            // Owned handles, not borrows of `self`: a wgpu handle is an
            // `Arc`, so the clone is a refcount, and the frame needs the
            // freedom to call `&mut self` between the draws — the sprite
            // bind groups are built, and cached, from inside the loop.
            self.line_pipeline.clone(),
            self.polyline_pipeline.clone(),
            self.circle_pipeline.clone(),
            self.rect_pipeline.clone(),
            self.shape_pipeline.clone(),
            self.sprite_pipeline.clone(),
            self.sprite_additive_pipeline.clone(),
            self.particle_pipeline.clone(),
            self.tilemap_pipeline.clone(),
        )
        else {
            return;
        };
        let Some(particle_index_buffer) = self.particle_index_buffer.clone() else {
            return;
        };

        // The frame's clear color: the last background node in paint order,
        // or the default when the frame has none.
        let clear = clear_color(&draws);
        // One attachment normally, two when the frame buffer carries emissive:
        // a pipeline declaring two outputs cannot draw into a pass offering one
        // any more than the other way round, so this slice's length is decided
        // by the same flag that chose the pipelines' entry points.
        let scene_attachments = [
            Some(RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: clear.r as f64,
                        g: clear.g as f64,
                        b: clear.b as f64,
                        a: clear.a as f64,
                    }),
                    store: StoreOp::Store,
                },
            }),
            emissive_attachment,
        ];

        self.note_phase(Phase::Pack, t_pack);
        let t_encode = now_millis();
        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor { label: None });
        // The frame's GPU draw-call count: incremented once per
        // `pass.draw` / `pass.draw_indexed` below, so draws that are skipped
        // (off-screen, background, light, empty) never count. The second
        // counter keeps the same increments for the draws tagged by the
        // `Diagnostics` overlay — its share of the frame's draw calls.
        let mut draw_calls: u32 = 0;
        let mut diagnostic_draws: u32 = 0;
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: None,
                color_attachments: &scene_attachments[..if two_attachments { 2 } else { 1 }],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // One pass for the whole frame. The background is cleared once
            // for the full target, then each draw sets the scissor to its
            // tight bounding box, so fragments outside it are discarded and
            // the fragment shader only runs over the pixels the object can
            // write. The viewport is left at the full target, so the
            // shaders' pixel coordinates stay absolute.
            let render_area = frame_area;
            // The index is the arena slot: see the pre-pass above. The list
            // moves into the loop, as it did — by value, so the arms keep
            // owning their draw's data.
            for (i, draw) in draws.into_iter().enumerate() {
                let Some([x, y, w, h]) = draw.scissor_rect(render_area) else {
                    // Fully outside the surface, or a background (which
                    // became the clear color); nothing to draw.
                    continue;
                };
                pass.set_scissor_rect(x, y, w, h);
                // No uniform is built here: the frame packed them all before
                // the pass, and an arm that needed one takes its offset out of
                // `arena_offsets` and slides its pipeline's bind group to it.
                match draw {
                    // Every parameter of the line went into the arena with
                    // the rest of the frame; the arm only says where.
                    Draw::Line { diagnostic, .. } => {
                        let bind_group = self.slot_bind_group(
                            "line pipeline",
                            &line_pipeline,
                            LINE_UNIFORM_BYTES,
                            false,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&line_pipeline);
                        pass.set_bind_group(0, &bind_group, &[self.arena_offsets[i]]);
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw(0..3, 0..1);
                    }
                    Draw::Polyline { diagnostic, .. } => {
                        let bind_group = self.slot_bind_group(
                            "polyline pipeline",
                            &polyline_pipeline,
                            POLYLINE_UNIFORM_BYTES,
                            false,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&polyline_pipeline);
                        pass.set_bind_group(0, &bind_group, &[self.arena_offsets[i]]);
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw(0..3, 0..1);
                    }
                    Draw::Circle { diagnostic, .. } => {
                        let bind_group = self.slot_bind_group(
                            "circle pipeline",
                            &circle_pipeline,
                            CIRCLE_UNIFORM_BYTES,
                            false,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&circle_pipeline);
                        pass.set_bind_group(0, &bind_group, &[self.arena_offsets[i]]);
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw(0..3, 0..1);
                    }
                    Draw::Rectangle { diagnostic, .. } => {
                        let bind_group = self.slot_bind_group(
                            "rectangle pipeline",
                            &rect_pipeline,
                            RECT_UNIFORM_BYTES,
                            false,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&rect_pipeline);
                        pass.set_bind_group(0, &bind_group, &[self.arena_offsets[i]]);
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw(0..3, 0..1);
                    }
                    Draw::Shape {
                        world, diagnostic, ..
                    } => {
                        if world.invert().is_none() {
                            // Degenerate transform; the shape collapses to a
                            // line or a point and its inverse does not exist —
                            // which is also why [`uniform_bytes`] left this
                            // draw's run empty.
                            continue;
                        }
                        let bind_group = self.slot_bind_group(
                            "shape pipeline",
                            &shape_pipeline,
                            SHAPE_UNIFORM_BYTES,
                            true,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&shape_pipeline);
                        pass.set_bind_group(0, &bind_group, &[self.arena_offsets[i]]);
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw(0..3, 0..1);
                    }
                    Draw::Sprite {
                        world,
                        data,
                        texture_size,
                        filter,
                        generation,
                        additive,
                        diagnostic,
                        program,
                        // The rest of the sprite — its box, tint, opacity,
                        // emission and sub-rectangle — reached the arena in the
                        // pre-pass; the draw carries only the offset.
                        ..
                    } => {
                        if world.invert().is_none() {
                            // Degenerate transform; the sprite collapses to a
                            // line or a point and its inverse does not exist.
                            // The inverse itself went into the arena, and the
                            // pre-pass left this draw's slot untouched for the
                            // very same question asked of the same transform,
                            // which is why the two walks cannot drift apart.
                            continue;
                        }
                        // Look up the GPU resources for this image, creating
                        // them on first use. Two sprites from the same file
                        // share one texture, so the image is uploaded once
                        // per file; glyph quads from the same atlas share
                        // one atlas texture the same way.
                        let key = (Arc::as_ptr(&data) as *const () as u64, generation);
                        let view = match self.sprite_resources.get(&key) {
                            Some(view) => view.clone(),
                            None => {
                                // This buffer may have recycled a freed
                                // buffer's address: evict the stale entry
                                // before inserting, so it can never serve
                                // pixels to a live buffer.
                                self.evict_recycled_buffer(key);
                                let view = self.sprite_texture(
                                    &data,
                                    [texture_size[0] as f32, texture_size[1] as f32],
                                );
                                self.sprite_resources.insert(key, view.clone());
                                view
                            }
                        };
                        // The filter picks the sampler, not the cache:
                        // bilinear and nearest-neighbor draws of one
                        // image share the texture and split only here.
                        let sampler = self.sampler_for(filter);
                        // The flag chooses a pipeline, not a bind group: the two
                        // share one layout, so an additive sprite reuses the
                        // cached bind group of an ordinary one from the same
                        // image without either knowing about it. A program
                        // is a second answer to the same question — the
                        // game's own source, compiled once and cached — and
                        // it too changes only the pipeline: the layout is
                        // the sprite's, so the bind group below is the same
                        // object an ordinary sprite of this image already
                        // uses, and the additive flag stands aside, one
                        // pipeline per program being the honest amount.
                        let custom = match program.as_ref() {
                            Some(source) => self.custom_pipeline(source),
                            None => None,
                        };
                        let pipeline: &RenderPipeline = match &custom {
                            Some(pipeline) => pipeline,
                            None if additive => &sprite_additive_pipeline,
                            None => &sprite_pipeline,
                        };
                        let bind_group = self.sprite_bind_group(
                            pipeline,
                            key,
                            matches!(filter, SpriteFilter::Linear),
                            &view,
                            &sampler,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(pipeline);
                        // The one number that is still per-draw, and it is a
                        // u32: where this draw's bytes landed in the arena.
                        pass.set_bind_group(0, &bind_group, &[self.arena_offsets[i]]);
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw(0..3, 0..1);
                    }
                    Draw::Particles {
                        data,
                        count,
                        color,
                        kind,
                        aspect,
                        sprite_data,
                        sprite_size,
                        sprite_generation,
                        lit,
                        lit_layers,
                        diagnostic,
                        ..
                    } => {
                        if count == 0 {
                            continue;
                        }
                        // The sampled texture: for a sprite batch, the
                        // batch's image — shared with the sprite pipeline's
                        // cache, so a particle image and a sprite from the
                        // same file upload once — and for the SDF kinds,
                        // which never sample, the 1x1 placeholder.
                        let (view, sampler) = match sprite_data.filter(|_| kind >= 1.5) {
                            Some(image) => {
                                // The image's stamped generation identifies
                                // the buffer: a rebuilt in-memory image
                                // gets a fresh one, so a recycled address
                                // can never hit a stale texture.
                                let key =
                                    (Arc::as_ptr(&image) as *const () as u64, sprite_generation);
                                let view = match self.sprite_resources.get(&key) {
                                    Some(view) => view.clone(),
                                    None => {
                                        self.evict_recycled_buffer(key);
                                        let view = self.sprite_texture(
                                            &image,
                                            [sprite_size[0] as f32, sprite_size[1] as f32],
                                        );
                                        self.sprite_resources.insert(key, view.clone());
                                        view
                                    }
                                };
                                // Particle images keep bilinear sampling:
                                // `ParticleShape` carries no filter.
                                (view, self.sampler_for(SpriteFilter::Linear))
                            }
                            None => self.particle_placeholder.clone(),
                        };
                        // The whole batch is one instanced draw: the shared
                        // index buffer expands every instance into a tight
                        // quad, and the fragment stage evaluates the batch's
                        // shape per pixel. The batch's uniform and instance
                        // data are this draw's own buffers: see
                        // [`Frost::particle_uniform`].
                        let uniform_data = particles_uniform_data(
                            [render_area[0] as f32, render_area[1] as f32],
                            color,
                            kind,
                            aspect,
                            lit,
                            lit_layers,
                        );
                        let (_uniform, _instances, bind_group) = self.particle_uniform(
                            &particle_pipeline,
                            &data,
                            &uniform_data,
                            &view,
                            &sampler,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&particle_pipeline);
                        pass.set_bind_group(0, &bind_group, &[]);
                        pass.set_index_buffer(
                            particle_index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw_indexed(0..6, 0, 0..count);
                    }
                    Draw::TileMap {
                        data,
                        count,
                        color,
                        atlas_data,
                        atlas_size,
                        atlas_generation,
                        filter,
                        lit,
                        lit_layers,
                        diagnostic,
                        ..
                    } => {
                        if count == 0 {
                            continue;
                        }
                        // The atlas rides the shared texture cache: a
                        // tileset drawn on the map and shown as a sprite
                        // (or a particle image) uploads one GPU texture.
                        let key = (
                            Arc::as_ptr(&atlas_data) as *const () as u64,
                            atlas_generation,
                        );
                        let view = match self.sprite_resources.get(&key) {
                            Some(view) => view.clone(),
                            None => {
                                self.evict_recycled_buffer(key);
                                let view = self.sprite_texture(
                                    &atlas_data,
                                    [atlas_size[0] as f32, atlas_size[1] as f32],
                                );
                                self.sprite_resources.insert(key, view.clone());
                                view
                            }
                        };
                        let sampler = self.sampler_for(filter);
                        let uniform_data = tilemap_uniform_data(
                            [render_area[0] as f32, render_area[1] as f32],
                            color,
                            lit,
                            lit_layers,
                        );
                        let (_uniform, _instances, bind_group) = self.tilemap_uniform(
                            &tilemap_pipeline,
                            &data,
                            &uniform_data,
                            &view,
                            &sampler,
                            &field_buffer,
                            &occluder_buffer,
                        );
                        pass.set_pipeline(&tilemap_pipeline);
                        pass.set_bind_group(0, &bind_group, &[]);
                        // The shared unit-quad index buffer — the very
                        // one the particle batch walks.
                        pass.set_index_buffer(
                            particle_index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        draw_calls += 1;
                        if diagnostic {
                            diagnostic_draws += 1;
                        }
                        pass.draw_indexed(0..6, 0, 0..count);
                    }
                    // A background's scissor rect is `None`, so it continued
                    // above; this arm keeps the match exhaustive.
                    Draw::Background { .. } => {}
                    // A light's scissor rect is `None`, so it continued
                    // above; this arm keeps the match exhaustive.
                    Draw::Light { .. } => {}
                    // Text is expanded into glyph sprites before the render
                    // loop, so it never reaches the match; this arm keeps it
                    // exhaustive.
                    Draw::Text { .. } => {}
                }
            }
        }
        // Fixed render size mode: stretch the buffer over the window — one
        // letterbox quad, one bilinear sample per window pixel, scaled down
        // to the content rectangle when the shapes differ (black bars from
        // the clear around it). The surface needs no clear when
        // rendering direct. A desk frame takes the same stretch — but the
        // desk performs it, onto the chain's own texture, on its own
        // thread and on its own time.
        let mut posted: Option<desk::DeskFrame> = None;
        if let (Some(t), Some(blit_pipeline)) = (target.as_ref(), self.blit_pipeline.as_ref()) {
            // A dozen small passes before the frame leaves for the window: the
            // emissive target in, four blurred levels out, which the stretch
            // below adds back as it samples. A dormant chain has no levels, so
            // this draws nothing at all when the app asked for no bloom.
            t.bloom.run(&mut encoder);
            self.queue.write_buffer(
                &t.fit_buffer,
                0,
                &fit_bytes(fit, t.bloom.weights, self.tone_map),
            );
            if desk_mode {
                // The frame is finished, and one queue orders the desk's
                // blit after this scene: the pair that draws the stretch —
                // this frame's pipeline, this buffer's bind group — goes
                // to the desk and the wait for the display starts there.
                // No slot dance: submits to one queue happen in order, so
                // a desk that has fallen behind still presents a whole
                // older frame, and postings it skips cost nothing the GPU
                // has not already spent.
                posted = Some(desk::DeskFrame {
                    pipeline: blit_pipeline.clone(),
                    bind_group: t.bind_group.clone(),
                    width: t.size[0],
                    height: t.size[1],
                });
            } else {
                let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                    label: Some("blit pass"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        // The guard after the acquire turned frames without
                        // a texture away; an inline stretch always has one.
                        view: surface_view
                            .as_ref()
                            .expect("an inline stretch has its surface texture"),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(blit_pipeline);
                pass.set_bind_group(0, &t.bind_group, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        // Put the target back for the next frame — or leave `self` empty,
        // so a surface that has since resized to exactly the render size
        // finds nothing to reuse and drops the buffer for good.
        self.blit_target = target;
        self.note_phase(Phase::Encode, t_encode);
        let t_submit = now_millis();
        self.queue.submit([encoder.finish()]);
        // Record this frame's processing time and draw-call count before the
        // present: the frame's own `Context` already went out without them,
        // so these values reach the next frame's, where they are the "last
        // frame's" values.
        //
        // The processing span ends at the submit's door, not after it, because
        // `submit` itself is a driver negotiation: whenever the swap chain
        // falls behind the display, the driver admits the next frame only
        // after a retrace, and that wait is display time — the same time the
        // acquire and the present already pay at the beat. A hosted panel
        // reports this very number as the cost of its drawing, and a wait at
        // the driver's door was being charged to the panel as if it had drawn
        // a frame twenty times its real cost — measured at one retrace long,
        // landing on whichever panel's submit met the queue first, wandering
        // from editor to editor as the queue filled and drained.
        self.frame_processing_ms = t_submit - t0;
        self.frame_cpu_ms = self.frame_processing_ms;
        self.frame_draw_calls = draw_calls;
        self.frame_diagnostic_draw_calls = diagnostic_draws;
        self.note_phase(Phase::Submit, t_submit);
        if let Some(desk) = self.desk.as_ref() {
            // The frame is in the queue; the desk carries it to the
            // display, and every wait left — admission, the present
            // handoff, the retrace itself — belongs to the desk's thread,
            // whose only job is to wait. This frame is over.
            if let Some(frame) = posted {
                desk.frame(frame);
                log::trace!("render: frame posted to the present desk");
            }
        } else {
            let t_present = now_millis();
            if let Some(output) = output {
                self.queue.present(output);
            }
            self.note_phase(Phase::Present, t_present);
            log::trace!("render: frame presented");
        }
        // A `Context::set_vsync` in this frame's process moved the user's
        // vsync request; this frame presented at the old mode, so the swap
        // chain reconfigures now — between frames — and the next frame
        // goes out at the new one. A no-op on every frame that saw no flip.
        self.apply_vsync_change();
    }

    /// Acquires the current surface texture.
    ///
    /// Returns the texture and whether the surface should be reconfigured
    /// because it is only suboptimal. A frame that gets no texture is counted
    /// rather than announced; see [`Self::surface_gone`].
    fn acquire_frame(&mut self) -> (Option<SurfaceTexture>, bool) {
        let Some(surface) = self.surface.as_ref() else {
            return (None, false);
        };
        if self.surface_unconfigured {
            // Asking a chain that was never configured is a wgpu panic, and
            // a panic is not something a guest may hand the host's thread.
            // The frame is skipped and counted; `render` asks the surface to
            // configure again. An unconfigured chain alone is not evidence
            // that the native surface was lost.
            self.surface_gone("surface not configured");
            if let Some(profile) = self.profile.as_mut() {
                profile.no_texture();
            }
            return (None, false);
        }
        match surface.get_current_texture() {
            CurrentSurfaceTexture::Success(tex) => {
                self.surface_back();
                (Some(tex), false)
            }
            CurrentSurfaceTexture::Suboptimal(tex) => {
                // Its own line each time, flood-risk included: unlike the two
                // below, this one is followed by a reconfigure, so a repeat is
                // a machine doing something and not merely waiting.
                log::info!("suboptimal surface texture, reconfiguring");
                if let Some(profile) = self.profile.as_mut() {
                    profile.suboptimal();
                }
                self.surface_back();
                (Some(tex), true)
            }
            failure => {
                let (reason, recovery) = surface_failure(&failure);
                if let Some(profile) = self.profile.as_mut() {
                    profile.no_texture();
                }
                self.surface_gone(reason);
                self.surface_needs_recreation |= recovery == SurfaceRecovery::Recreate;
                (None, recovery == SurfaceRecovery::Reconfigure)
            }
        }
    }

    /// Note one frame the surface would not give, and say so only if this is
    /// the spell's first: the first frame is news, the two-thousand-and-first
    /// is the same news, and the useful part — how long it lasted — is not
    /// knowable until it ends.
    fn surface_gone(&mut self, why: &'static str) {
        match &mut self.surface_gone {
            Some((_, frames)) => *frames += 1,
            None => {
                log::info!("{why}, skipping frames");
                self.surface_gone = Some((why, 1));
            }
        }
    }

    /// And note the frame that did get one, which is where the spell's length
    /// is finally worth printing.
    fn surface_back(&mut self) {
        self.surface_needs_recreation = false;
        if let Some((why, frames)) = self.surface_gone.take() {
            log::info!("surface back after {frames} skipped frames ({why})");
        }
    }
}

/// Drives `future` on this thread until it completes.
///
/// Native only: in the browser the main thread cannot block on a future,
/// because the browser only resolves it once the thread is free. See
/// [`run`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut cx = TaskContext::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    // The spin is load-bearing — a noop waker is never woken, so
    // only another poll moves the future — but it must not be
    // greedy. What these futures wait on (adapter enumeration,
    // device creation) completes on threads the OS has to schedule,
    // and a thread that never yields its slice starves the very
    // workers it waits for; a test suite running several GPU tests
    // concurrently turns every one of them into such a thread, and
    // under a driver stack that answers slowly (D3D12) minutes
    // instead of seconds. Yield every spin; after a few dozen
    // unproductive turns, sleep a millisecond — patience a driver
    // can bank on, at a cost no frame has ever noticed.
    let mut spins = 0u32;
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        spins += 1;
        if spins > 64 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        } else {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_and_busy_surfaces_do_not_request_recreation() {
        for result in [
            CurrentSurfaceTexture::Occluded,
            CurrentSurfaceTexture::Timeout,
            CurrentSurfaceTexture::Validation,
        ] {
            assert_eq!(surface_failure(&result).1, SurfaceRecovery::Retry);
        }
        assert_eq!(
            surface_failure(&CurrentSurfaceTexture::Outdated).1,
            SurfaceRecovery::Reconfigure
        );
        assert_eq!(
            surface_failure(&CurrentSurfaceTexture::Lost).1,
            SurfaceRecovery::Recreate
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn hidden_maintenance_waits_and_preserves_earlier_future_deadlines() {
        use std::time::{Duration, Instant};
        use winit::event_loop::ControlFlow;
        let now = Instant::now();
        let next = now + Duration::from_millis(20);
        for flow in [
            ControlFlow::Poll,
            ControlFlow::Wait,
            ControlFlow::WaitUntil(now - Duration::from_millis(1)),
            ControlFlow::WaitUntil(now),
            ControlFlow::WaitUntil(next + Duration::from_secs(1)),
        ] {
            assert_eq!(hidden_wake_deadline(now, flow), next);
        }
        let earlier = now + Duration::from_millis(5);
        assert_eq!(
            hidden_wake_deadline(now, ControlFlow::WaitUntil(earlier)),
            earlier
        );
        // An unrelated event before the deadline must not postpone maintenance.
        assert_eq!(
            hidden_wake_deadline(now + Duration::from_millis(1), ControlFlow::WaitUntil(next)),
            next
        );
    }

    #[test]
    fn existing_processes_keep_rendering_while_occluded_by_default() {
        struct Game;
        impl Process for Game {
            fn process(&mut self, _: &mut crate::Context, _: f32) {}
        }
        assert!(Game.render_when_occluded());
    }

    /// A macOS fullscreen transition as it was measured on the notch Mac of
    /// `docs/benchmarking.md` §17: five sizes inside a second, one of them
    /// taller than the display the window is being animated into, and the
    /// engine must rebuild once, for the size the window actually keeps.
    /// Asked with the Mac's settle, on every platform.
    #[test]
    fn an_animation_through_sizes_rebuilds_once_for_the_last_one() {
        let mut pending = PendingResize::default();
        // A quiet window asks and is given nothing.
        assert_eq!(pending.due_after(0.0, 100.0), None);

        // The flight, at display rate: 16 ms apart, and four of these five
        // sizes are positions in an animation rather than a window's home.
        for (t, (w, h)) in [
            (0.0, (4112, 2572)),
            (16.0, (4112, 2658)),
            (32.0, (4112, 2572)),
            (48.0, (4112, 2714)),
            (64.0, (4112, 2572)),
        ] {
            pending.note(w, h, t);
            assert_eq!(
                pending.due_after(t, 100.0),
                None,
                "the window is still in the air"
            );
        }

        // Frames tick past while it settles; none of them rebuilds.
        for t in [70.0, 100.0, 140.0] {
            assert_eq!(pending.due_after(t, 100.0), None);
        }

        // A hundred ms after the last event: once, and only once.
        assert_eq!(pending.due_after(164.0, 100.0), Some((4112, 2572)));
        assert_eq!(
            pending.due_after(200.0, 100.0),
            None,
            "one rebuild per settle"
        );
    }

    /// The other half of the Mac's promise: a dragged window lags the pointer
    /// by at most the settle window, and lands on the size the pointer was
    /// left at.
    #[test]
    fn a_drag_settles_at_the_size_it_was_left_at() {
        let mut pending = PendingResize::default();
        pending.note(1280, 720, 0.0);
        assert_eq!(
            pending.due_after(99.0, 100.0),
            None,
            "just short is not settled"
        );
        assert_eq!(pending.due_after(100.0, 100.0), Some((1280, 720)));

        // A new drag is a new question: the clock restarts and whatever was
        // pending is forgotten rather than delivered late.
        pending.note(800, 600, 120.0);
        pending.note(640, 480, 130.0);
        assert_eq!(pending.due_after(230.0, 100.0), Some((640, 480)));
        assert_eq!(pending.due_after(300.0, 100.0), None);
    }

    /// What the record holds off macOS: the aspect correction, and a repair
    /// no live path took, owed one short settle after the pointer stops —
    /// long enough that a drag's 8–16 ms of pointer rhythm pays no window
    /// move, short enough that the correction lands a blink after the drag.
    /// The chain and layout themselves do not wait (they follow the size in
    /// the reported event, ahead of this record); on the Mac the same clock
    /// still defers the whole resize, the flight's sizes and all.
    #[test]
    fn off_macos_the_record_holds_the_correction_for_the_pause() {
        let mut pending = PendingResize::default();
        pending.note(1280, 720, 50.0);
        assert_eq!(pending.due_after(50.0, 0.0), Some((1280, 720)));
        assert_eq!(pending.due_after(51.0, 0.0), None, "and only once");

        // The shipped `due`: the Mac waits out the long settle of its
        // flight, everyone else the short settle of a correction nobody is
        // holding.
        let mut pending = PendingResize::default();
        pending.note(640, 480, 10.0);
        if cfg!(target_os = "macos") {
            assert_eq!(
                pending.due(60.0),
                None,
                "the Mac still waits out the flight"
            );
            assert_eq!(pending.due(110.0), Some((640, 480)));
        } else {
            assert_eq!(
                pending.due(69.0),
                None,
                "mid-drag nothing corrects the window: it is being held"
            );
            assert_eq!(pending.due(70.0), Some((640, 480)));
        }
    }

    /// Whose drag a burst of pump frames belongs to. A rack and its plugin
    /// editors share one event loop, and the frames a drag posts arrive for the
    /// window being moved *and* the windows standing still beside it. Measured
    /// with two editors open and one dragged: the rack was asked 117 times in
    /// 2.26 s, drew one frame and dropped the rest — still for the whole drag of
    /// somebody else's window, while that editor painted at 43–63 fps.
    #[test]
    fn only_the_window_being_moved_goes_quiet() {
        const RACK: u64 = 1;
        const EDITOR: u64 = 2;

        // Our own window, moving right now: these are the drag's frames.
        assert!(drag_is_ours(Some((RACK, 1_000.0)), RACK, 1_016.0));
        // Still held at the far edge of what a move is trusted for.
        assert!(drag_is_ours(Some((RACK, 1_000.0)), RACK, 1_250.0));
        // A move past that is a window that has been let go, not a drag.
        assert!(!drag_is_ours(Some((RACK, 1_000.0)), RACK, 1_250.1));
        // Another window's drag leaves ours drawing.
        assert!(!drag_is_ours(Some((EDITOR, 1_000.0)), RACK, 1_016.0));
        // And a window that has never reported a move at all is never judged.
        assert!(!drag_is_ours(None::<(u64, f64)>, RACK, 1_016.0));
    }

    /// The character each press types, as the door in front of the text
    /// fields reads it.
    ///
    /// The fields' own tests feed themselves a keyboard — held keys and the
    /// character each typed — and so they can only test what the engine
    /// claims to have heard. That is how a space bar went missing from every
    /// naming field in this family while those tests stayed green: the harness
    /// handed the field a `(' ', Space)` the windowed backend never produced,
    /// because winit reports the space bar as a *named* key on Windows. This
    /// is the half of the seam nobody was holding.
    #[test]
    fn a_press_types_its_character_and_the_space_bar_types_one_too() {
        use winit::keyboard::Key;
        // Spelled characters pass straight through, layout and all.
        assert_eq!(typed_char(&Key::Character("+".into())), Some('+'));
        assert_eq!(typed_char(&Key::Character("å".into())), Some('å'));
        assert_eq!(typed_char(&Key::Character("ab".into())), Some('a'));
        // The named space types the space character, which is the only thing
        // a field can insert: `accepts(InputKind::Name, ' ')` is already true,
        // and a name's two words have to meet somewhere.
        assert_eq!(typed_char(&Key::Named(NamedKey::Space)), Some(' '));
        // The rest of the named keys command rather than type. A field that
        // inserted these would hold a name nobody could have typed: Enter is
        // the commit, Escape the way out, Tab the next widget.
        for key in [
            NamedKey::Enter,
            NamedKey::Escape,
            NamedKey::Tab,
            NamedKey::Backspace,
            NamedKey::ArrowLeft,
        ] {
            assert_eq!(typed_char(&Key::Named(key)), None, "{key:?} types nothing");
        }
        assert_eq!(
            typed_char(&Key::Unidentified(winit::keyboard::NativeKey::Unidentified)),
            None
        );
        // A dead key is a keypress waiting for its second half: the accent
        // alone types nothing, and the composed character arrives on the next
        // press as a spelled one.
        assert_eq!(typed_char(&Key::Dead(Some('\u{301}'))), None);
    }
}
