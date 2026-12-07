//! Main-thread native smoke check; no GPU or application window is needed.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]
#[cfg(target_os = "macos")]
fn main() {
    use objc2::{MainThreadMarker, rc::Retained, runtime::AnyClass};
    use objc2_app_kit::NSView;
    use objc2_quartz_core::CAMetalLayer;
    use raw_window_handle::{
        AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
    };
    struct View(Retained<NSView>);
    impl HasWindowHandle for View {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(
                std::ptr::NonNull::from(&*self.0).cast(),
            ));
            // SAFETY: the returned borrow cannot outlive the retained NSView.
            Ok(unsafe { WindowHandle::borrow_raw(raw) })
        }
    }
    let main = MainThreadMarker::new().expect("Run this check on the main thread");
    for scale in [1.0, 2.0] {
        let view = View(NSView::new(main));
        macos_metal_view::prepare(&view, scale).unwrap();
        let first = view.0.layer().unwrap().downcast::<CAMetalLayer>().unwrap();
        macos_metal_view::prepare(&view, scale + 0.5).unwrap();
        let second = view.0.layer().unwrap().downcast::<CAMetalLayer>().unwrap();
        assert!(
            std::ptr::eq(&*first, &*second),
            "Surface recovery must reuse the layer"
        );
        assert_eq!(second.contentsScale(), scale + 0.5);
    }
    assert!(
        AnyClass::get(c"RawWindowMetalLayer").is_none(),
        "Must not register the conflicting observer class"
    );
    // The caption conversation, on the one thread it lives on and over a
    // view that is real — the witness a harness thread cannot give.
    {
        use macos_metal_view::{offer_title, take_title, title_taken};
        let view = View(NSView::new(main));
        let raw = Retained::as_ptr(&view.0)
            .cast_mut()
            .cast::<core::ffi::c_void>();
        assert_eq!(take_title(raw), None, "nothing was offered");
        assert!(!title_taken(raw));
        assert!(offer_title(raw, "Nice Echo - live"), "offer sticks");
        assert_eq!(take_title(raw).as_deref(), Some("Nice Echo - live"));
        assert!(title_taken(raw), "the editor hears it was shown");
        // The shown offer is spent — and its TAKEN mark must never read
        // back as an empty caption, the bug that renamed a frame to nothing.
        assert_eq!(take_title(raw), None, "a shown offer is not standing");
        assert!(offer_title(raw, "Nice Echo - Drum Classic 1"));
        assert_eq!(
            take_title(raw).as_deref(),
            Some("Nice Echo - Drum Classic 1")
        );
        assert!(
            !offer_title(raw, ""),
            "empty words are an answer, never an offer"
        );
        assert_eq!(
            macos_metal_view::view_handle(&view).map(|p| p as *mut core::ffi::c_void),
            Some(raw),
            "the view handle names this view"
        );
    }
    println!("Metal view preparation and reuse passed without registering an observer class");
    println!("Caption offer, take, and answer-back passed on the main thread");
}
#[cfg(not(target_os = "macos"))]
fn main() {
    println!("macOS-only check");
}
