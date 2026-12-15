//! AppKit windows owned by an embedded Rack. The host already runs AppKit.
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{
    NSBackingStoreType, NSView, NSWindow, NSWindowOrderingMode, NSWindowStyleMask,
};
use raw_window_handle::{
    AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
};
use std::ptr::NonNull;

pub struct CocoaFrame {
    window: Retained<NSWindow>,
    content: Retained<NSView>,
}

impl CocoaFrame {
    pub fn open(
        parent: &impl HasWindowHandle,
        title: &str,
        size: [u32; 2],
    ) -> Result<Self, String> {
        let main =
            MainThreadMarker::new().ok_or("Rack editor windows require AppKit's main thread")?;
        let borrowed = parent.window_handle().map_err(|error| error.to_string())?;
        let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
            return Err("The host did not supply an AppKit view".into());
        };
        // SAFETY: the parent handle borrows a live NSView and this call is on the main thread.
        let parent_view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let owner = parent_view
            .window()
            .ok_or("The Rack editor has no host window")?;
        let mut rect = parent_view.bounds();
        rect.origin = owner.frame().origin;
        rect.origin.x += 32.0;
        rect.origin.y += 32.0;
        rect.size.width = f64::from(size[0]);
        rect.size.height = f64::from(size[1]);
        let style =
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable;
        // SAFETY: the rectangle is in AppKit points and the window is allocated on
        // the main thread. Retained owns the window, so close must not release it.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                main.alloc(),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        let content = window
            .contentView()
            .ok_or("AppKit did not create an editor content view")?;
        let frame = window.constrainFrameRect_toScreen(window.frame(), owner.screen().as_deref());
        window.setFrameOrigin(frame.origin);
        // SAFETY: this is a fresh window with no parent. The owner is a live
        // ancestor of the Rack panel, so the relationship cannot create a cycle.
        unsafe { owner.addChildWindow_ordered(&window, NSWindowOrderingMode::Above) };
        let frame = Self { window, content };
        frame.rename(title);
        Ok(frame)
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
    }

    pub fn has_closed(&self) -> bool {
        // AppKit hides child windows with their parent. That is not a close.
        !self.window.isVisible()
            && self
                .window
                .parentWindow()
                .is_none_or(|parent| parent.isVisible() && !parent.isMiniaturized())
    }

    pub fn rename(&self, title: &str) {
        self.window
            .setTitle(&objc2_foundation::NSString::from_str(title));
    }

    pub fn set_resizable(&self, resizable: bool) {
        let mut style = self.window.styleMask();
        style.set(NSWindowStyleMask::Resizable, resizable);
        self.window.setStyleMask(style);
    }

    pub fn client_size(&self) -> [u32; 2] {
        let size = self.content.bounds().size;
        [
            size.width.round().max(1.0) as u32,
            size.height.round().max(1.0) as u32,
        ]
    }

    pub fn set_client_size(&self, size: [u32; 2]) {
        if self.client_size() != size {
            let mut native = self.content.bounds().size;
            native.width = f64::from(size[0]);
            native.height = f64::from(size[1]);
            self.window.setContentSize(native);
        }
    }

    pub fn live_resize(&self) -> bool {
        self.window.inLiveResize()
    }

    pub fn scale_factor(&self) -> f64 {
        self.window.backingScaleFactor()
    }
}

impl HasWindowHandle for CocoaFrame {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        MainThreadMarker::new().ok_or(HandleError::Unavailable)?;
        let view = NonNull::from(&*self.content).cast();
        // SAFETY: this frame retains the NSView for the lifetime of the handle.
        Ok(unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::AppKit(AppKitWindowHandle::new(view)))
        })
    }
}

impl Drop for CocoaFrame {
    fn drop(&mut self) {
        if let Some(owner) = self.window.parentWindow() {
            owner.removeChildWindow(&self.window);
        }
        self.window.close();
    }
}
