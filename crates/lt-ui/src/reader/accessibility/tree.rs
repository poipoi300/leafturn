//! AccessKit trees as an assistive technology receives them, in tests.
//!
//! GPUI's test window never starts its accessibility adapter, so the tree it
//! builds is out of reach of `TestApp`. This platform's windows start it on
//! open, as Orca does when it connects, and record each `TreeUpdate` GPUI
//! sends. A frame is drawn the way a platform asks for one, through the
//! window's frame request, so a view GPUI caches is reused exactly as it is
//! on a real display.
//!
//! Each window also keeps the application id it was opened with, the Wayland
//! `app_id` and X11 `WM_CLASS` a desktop would see.
//!
//! The platform is an embedder's: [`gpui_kit::Application::run_embedded`]
//! returns at once, the tests drive tasks through a `TestDispatcher`, and
//! nothing reaches a display server, a sound device or the session bus.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use futures_channel::oneshot;
use gpui_kit::{
    A11yCallbacks, AnyWindowHandle, App, Application, ApplicationHandle, BackgroundExecutor,
    Bounds, Capslock, ClipboardItem, CursorStyle, DispatchEventResult, DummyKeyboardMapper,
    ForegroundExecutor, GpuSpecs, HeadlessAtlas, IntoElement, Keymap, Keystroke, Menu, MenuItem,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, NoopTextSystem, OperatingSystem,
    PathPromptOptions, Pixels, Platform, PlatformAtlas, PlatformDisplay, PlatformInfo,
    PlatformInput, PlatformInputHandler, PlatformKeyboardLayout, PlatformKeyboardMapper,
    PlatformTarget, PlatformTextSystem, PlatformWindow, Point, PromptButton, PromptLevel, Render,
    RequestFrameOptions, Result, Role, Scene, Size, Task, TestDispatcher, ThermalState, Window,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowHandle,
    WindowOptions, WindowParams, WindowVisibility,
    accesskit::{Live, NodeId, Rect, TreeUpdate},
    point, px, size,
};

/// The node GPUI gives every window's root.
const ROOT: NodeId = NodeId(0);

/// An application whose windows report their accessibility trees.
pub(crate) struct AccessKitApp {
    app: ApplicationHandle,
    dispatcher: TestDispatcher,
    platform: Rc<RecordingPlatform>,
}

impl AccessKitApp {
    pub fn new() -> Self {
        let dispatcher = TestDispatcher::new(0);
        let platform = Rc::new(RecordingPlatform::new(&dispatcher));
        let app = Application::with_platform(platform.clone()).run_embedded(|cx| {
            // Page moves end at once, so every frame shows where they land.
            cx.set_reduce_motion(true);
        });
        Self {
            app,
            dispatcher,
            platform,
        }
    }

    /// Runs `f` against the app, then every task it started.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R {
        let result = self.app.update(f);
        self.dispatcher.run_until_parked();
        result
    }

    /// Opens a 1280 × 800 window whose root view `build` makes.
    pub fn open<V: Render + 'static>(
        &mut self,
        build: impl FnOnce(&mut Window, &mut gpui_kit::Context<V>) -> V,
    ) -> WindowHandle<V> {
        use gpui_kit::AppContext as _;

        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(800.0)));
        let handle = self.update(|cx| {
            crate::window::open(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..WindowOptions::default()
                },
                cx,
                |window, cx| cx.new(|cx| build(window, cx)),
            )
            .expect("the recording platform opens every window")
        });
        self.frame();
        handle
    }

    /// Runs `f` in `window`, then the tasks it started and a frame.
    pub fn update_window<V: Render + 'static, R>(
        &mut self,
        window: WindowHandle<V>,
        f: impl FnOnce(&mut V, &mut Window, &mut gpui_kit::Context<V>) -> R,
    ) -> R {
        let result = self.update(|cx| {
            window
                .update(cx, f)
                .expect("the window is open while the test uses it")
        });
        self.frame();
        result
    }

    /// Types `keys`, space separated, into `window`, with a frame after each.
    pub fn keys<V: 'static>(&mut self, window: WindowHandle<V>, keys: &str) {
        for key in keys.split_whitespace() {
            let keystroke = Keystroke::parse_with_os(key, OperatingSystem::Linux)
                .expect("a test keystroke parses");
            // As the platform delivers input: to the window, not into an
            // update of its root view.
            self.update(|cx| {
                gpui_kit::AppContext::update_window(cx, window.into(), |_, window, cx| {
                    window.dispatch_keystroke(keystroke, cx);
                })
                .expect("the window is open while the test uses it");
            });
            self.frame();
        }
    }

    /// Delivers a pointer event to `window`, then a frame.
    pub fn input<V: 'static>(&mut self, window: WindowHandle<V>, event: PlatformInput) {
        self.update(|cx| {
            gpui_kit::AppContext::update_window(cx, window.into(), |_, window, cx| {
                window.dispatch_event(event, cx);
            })
            .expect("the window is open while the test uses it");
        });
        self.frame();
    }

    /// Clicks the middle of the node with `role` named `name`, as a pointer
    /// user does.
    pub fn click<V: 'static>(&mut self, window: WindowHandle<V>, role: Role, name: &str) {
        let rect = self
            .tree(window)
            .0
            .into_iter()
            .find(|node| node.role == role && node.name.as_deref() == Some(name))
            .and_then(|node| node.bounds)
            .unwrap_or_else(|| panic!("no {role:?} named {name:?} is on screen"));
        #[expect(clippy::cast_possible_truncation, reason = "window pixels fit an f32")]
        let position = point(
            px(((rect.x0 + rect.x1) / 2.0) as f32),
            px(((rect.y0 + rect.y1) / 2.0) as f32),
        );
        self.input(
            window,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
        );
        self.input(
            window,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        );
    }

    /// Settles the tasks, then answers each window's request for a frame the
    /// way a compositor does. A window that nothing invalidated draws nothing.
    pub fn frame(&mut self) {
        self.dispatcher.run_until_parked();
        let windows = self.platform.windows.borrow().clone();
        for window in windows {
            window.request_frame();
        }
        self.dispatcher.run_until_parked();
    }

    /// The window's latest tree, as the adapter holds it.
    pub fn tree<V: 'static>(&self, window: WindowHandle<V>) -> Tree {
        self.recording(window.into()).tree()
    }

    /// What a screen reader was told to announce in `window`, in order.
    pub fn announcements<V: 'static>(&self, window: WindowHandle<V>) -> Vec<String> {
        self.recording(window.into()).announcements()
    }

    /// The application id `window` was opened with: its Wayland `app_id`
    /// and X11 `WM_CLASS` on a desktop.
    pub fn app_id(&self, window: AnyWindowHandle) -> Option<String> {
        self.recording(window).app_id.clone()
    }

    /// How many trees `window` has sent.
    pub fn updates<V: 'static>(&self, window: WindowHandle<V>) -> usize {
        self.recording(window.into()).updates.borrow().len()
    }

    fn recording(&self, window: AnyWindowHandle) -> Rc<WindowState> {
        self.platform
            .windows
            .borrow()
            .iter()
            .find(|state| state.handle == window)
            .cloned()
            .expect("the window was opened on this platform")
    }
}

/// One node as assistive technology sees it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Accessible {
    pub role: Role,
    pub name: Option<String>,
    /// What is announced after the name.
    pub description: Option<String>,
    pub live: Live,
    pub focused: bool,
    pub selected: Option<bool>,
    pub clickable: bool,
    /// Where it is, in window pixels: the recording window's scale is 1.
    pub bounds: Option<Rect>,
}

/// The nodes reachable from a window's root, in tree order.
#[derive(Clone, Debug)]
pub(crate) struct Tree(pub Vec<Accessible>);

impl Tree {
    /// The names of the nodes with `role`.
    pub fn names(&self, role: Role) -> Vec<String> {
        self.0
            .iter()
            .filter(|node| node.role == role)
            .map(|node| node.name.clone().unwrap_or_default())
            .collect()
    }

    /// The focused node.
    pub fn focused(&self) -> &Accessible {
        self.0
            .iter()
            .find(|node| node.focused)
            .expect("a tree always has a focus")
    }

    /// Every `(role, name)` pair, for comparing two trees.
    pub fn outline(&self) -> Vec<(Role, Option<String>)> {
        self.0
            .iter()
            .map(|node| (node.role, node.name.clone()))
            .collect()
    }
}

/// GPUI's handler for a platform's request to draw a frame.
type FrameRequest = Box<dyn FnMut(RequestFrameOptions)>;

/// What one window sent its adapter.
struct WindowState {
    handle: AnyWindowHandle,
    app_id: Option<String>,
    bounds: Cell<Bounds<Pixels>>,
    fullscreen: Cell<bool>,
    atlas: Arc<HeadlessAtlas>,
    input_handler: RefCell<Option<PlatformInputHandler>>,
    request_frame: RefCell<Option<FrameRequest>>,
    updates: RefCell<Vec<TreeUpdate>>,
}

impl WindowState {
    fn request_frame(&self) {
        // GPUI keeps the callback for the window's life; taking it for the
        // call lets the frame borrow the state again.
        let mut callback = self
            .request_frame
            .borrow_mut()
            .take()
            .expect("GPUI asks for frames as it opens a window");
        callback(RequestFrameOptions {
            require_presentation: true,
            ..RequestFrameOptions::default()
        });
        *self.request_frame.borrow_mut() = Some(callback);
    }

    /// The last tree, walked from the root as the adapter does. GPUI sends
    /// every node each frame, so a node no parent lists is gone.
    fn tree(&self) -> Tree {
        let updates = self.updates.borrow();
        let update = updates
            .last()
            .expect("a window sends its tree when the adapter starts");
        let nodes: HashMap<NodeId, &gpui_kit::accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();
        let mut out = Vec::new();
        let mut pending = vec![ROOT];
        while let Some(id) = pending.pop() {
            let node = nodes[&id];
            out.push(Accessible {
                role: node.role(),
                name: node.label().map(str::to_owned),
                description: node.description().map(str::to_owned),
                live: node.live().unwrap_or(Live::Off),
                focused: update.focus == id,
                selected: node.is_selected(),
                clickable: node.supports_action(gpui_kit::accesskit::Action::Click),
                bounds: node.bounds(),
            });
            pending.extend(node.children().iter().rev());
        }
        Tree(out)
    }

    /// The announcements AccessKit's AT-SPI adapter makes: a live node that
    /// arrives with a name, and a live node whose name changes.
    fn announcements(&self) -> Vec<String> {
        let mut said = Vec::new();
        let mut names: HashMap<NodeId, Option<String>> = HashMap::new();
        for update in self.updates.borrow().iter() {
            let mut now = HashMap::new();
            for (id, node) in &update.nodes {
                if node.live().is_none_or(|live| live == Live::Off) {
                    continue;
                }
                let name = node.label().map(str::to_owned);
                let before = names.get(id);
                if before.is_none_or(|before| *before != name)
                    && let Some(name) = &name
                {
                    said.push(name.clone());
                }
                now.insert(*id, name);
            }
            names = now;
        }
        said
    }
}

struct RecordingWindow(Rc<WindowState>);

impl raw_window_handle::HasWindowHandle for RecordingWindow {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        Err(raw_window_handle::HandleError::NotSupported)
    }
}

impl raw_window_handle::HasDisplayHandle for RecordingWindow {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Err(raw_window_handle::HandleError::NotSupported)
    }
}

impl PlatformWindow for RecordingWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.bounds.get()
    }

    fn is_maximized(&self) -> bool {
        false
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.bounds().size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let mut bounds = self.0.bounds.get();
        bounds.size = size;
        self.0.bounds.set(bounds);
    }

    fn scale_factor(&self) -> f32 {
        1.0
    }

    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn mouse_position(&self) -> Point<Pixels> {
        Point::default()
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }

    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        *self.0.input_handler.borrow_mut() = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.input_handler.borrow_mut().take()
    }

    /// The app draws its prompts in the window.
    fn prompt(
        &self,
        _: PromptLevel,
        _: &str,
        _: Option<&str>,
        _: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        None
    }

    fn activate(&self) {}

    fn is_active(&self) -> bool {
        true
    }

    fn visibility(&self) -> WindowVisibility {
        WindowVisibility::Visible
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn set_title(&mut self, _: &str) {}

    fn set_background_appearance(&self, _: WindowBackgroundAppearance) {}

    fn minimize(&self) {}

    fn zoom(&self) {}

    fn toggle_fullscreen(&self) {
        self.0.fullscreen.set(!self.0.fullscreen.get());
    }

    fn is_fullscreen(&self) -> bool {
        self.0.fullscreen.get()
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        *self.0.request_frame.borrow_mut() = Some(callback);
    }

    fn on_input(&self, _: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {}

    fn on_active_status_change(&self, _: Box<dyn FnMut(bool)>) {}

    fn on_visibility_change(&self, _: Box<dyn FnMut(WindowVisibility)>) {}

    fn on_hover_status_change(&self, _: Box<dyn FnMut(bool)>) {}

    fn on_resize(&self, _: Box<dyn FnMut(Size<Pixels>, f32)>) {}

    fn on_moved(&self, _: Box<dyn FnMut()>) {}

    fn on_display_changed(&self, _: Box<dyn FnMut()>) {}

    fn on_should_close(&self, _: Box<dyn FnMut() -> bool>) {}

    fn on_hit_test_window_control(&self, _: Box<dyn FnMut() -> Option<WindowControlArea>>) {}

    fn on_close(&self, _: Box<dyn FnOnce()>) {}

    fn on_appearance_changed(&self, _: Box<dyn FnMut()>) {}

    fn draw(&self, _: &Scene) {}

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.atlas.clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    #[cfg(target_os = "windows")]
    fn get_raw_handle(&self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(std::ptr::null_mut())
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }

    fn update_ime_position(&self, _: Bounds<Pixels>) {}

    /// Connects an assistive technology at once, as Orca does on a desktop
    /// where it is running.
    fn a11y_init(&self, callbacks: A11yCallbacks) {
        let initial = (callbacks.activation)().expect("GPUI answers activation with its tree");
        self.0.updates.borrow_mut().push(initial);
    }

    fn a11y_tree_update(&self, update: TreeUpdate) {
        self.0.updates.borrow_mut().push(update);
    }
}

/// The platform: windows that record, a deterministic executor, no display,
/// no clipboard of its own and nothing outside the process.
struct RecordingPlatform {
    background: BackgroundExecutor,
    foreground: ForegroundExecutor,
    windows: RefCell<Vec<Rc<WindowState>>>,
}

impl RecordingPlatform {
    fn new(dispatcher: &TestDispatcher) -> Self {
        let dispatcher = Arc::new(dispatcher.clone());
        Self {
            background: BackgroundExecutor::new(dispatcher.clone()),
            foreground: ForegroundExecutor::new(dispatcher),
            windows: RefCell::default(),
        }
    }
}

struct Layout;

impl PlatformKeyboardLayout for Layout {
    fn id(&self) -> &str {
        "us"
    }

    fn name(&self) -> &str {
        "English (US)"
    }
}

/// What an embedded test app never asks of its platform.
const UNUSED: &str = "the accessibility tests do not use this";

impl Platform for RecordingPlatform {
    fn platform_info(&self) -> PlatformInfo {
        PlatformInfo {
            os: OperatingSystem::Linux,
            target: PlatformTarget::Native,
        }
    }

    fn background_executor(&self) -> BackgroundExecutor {
        self.background.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        Arc::new(NoopTextSystem)
    }

    /// The embedder's run loop: launch, and give control back.
    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        on_finish_launching();
    }

    fn quit(&self) {}

    fn restart(&self, _: Option<PathBuf>, _: Vec<std::ffi::OsString>) {}

    fn activate(&self, _: bool) {}

    fn hide(&self) {}

    fn hide_other_apps(&self) {}

    fn unhide_other_apps(&self) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        Vec::new()
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn on_displays_changed(&self, _: Box<dyn FnMut()>) {}

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.windows.borrow().last().map(|window| window.handle)
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        let state = Rc::new(WindowState {
            handle,
            app_id: params.app_id,
            bounds: Cell::new(params.bounds),
            fullscreen: Cell::new(false),
            atlas: Arc::new(HeadlessAtlas::default()),
            input_handler: RefCell::default(),
            request_frame: RefCell::default(),
            updates: RefCell::default(),
        });
        self.windows.borrow_mut().push(state.clone());
        Ok(Box::new(RecordingWindow(state)))
    }

    fn window_appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }

    fn open_url(&self, _: &str) {
        unreachable!("{UNUSED}")
    }

    fn on_open_urls(&self, _: Box<dyn FnMut(Vec<String>)>) {}

    fn register_url_scheme(&self, _: &str) -> Task<Result<()>> {
        unreachable!("{UNUSED}")
    }

    fn prompt_for_paths(
        &self,
        _: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        unreachable!("{UNUSED}")
    }

    fn prompt_for_new_path(
        &self,
        _: &Path,
        _: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        unreachable!("{UNUSED}")
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        false
    }

    fn reveal_path(&self, _: &Path) {
        unreachable!("{UNUSED}")
    }

    fn open_with_system(&self, _: &Path) {
        unreachable!("{UNUSED}")
    }

    fn on_quit(&self, _: Box<dyn FnMut() -> bool>) {}

    fn on_reopen(&self, _: Box<dyn FnMut()>) {}

    fn on_system_sleep(&self, _: Box<dyn FnMut()>) {}

    fn on_system_wake(&self, _: Box<dyn FnMut()>) {}

    fn set_menus(&self, _: Vec<Menu>, _: &Keymap) {}

    fn set_dock_menu(&self, _: Vec<MenuItem>, _: &Keymap) {}

    fn on_app_menu_action(&self, _: Box<dyn FnMut(&dyn gpui_kit::Action)>) {}

    fn on_will_open_app_menu(&self, _: Box<dyn FnMut()>) {}

    fn on_validate_app_menu_command(&self, _: Box<dyn FnMut(&dyn gpui_kit::Action) -> bool>) {}

    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    fn on_thermal_state_change(&self, _: Box<dyn FnMut()>) {}

    fn prevent_idle_sleep(&self, _: &str) -> Task<Result<gpui_kit::ActivityGuard>> {
        unreachable!("{UNUSED}")
    }

    fn app_path(&self) -> Result<PathBuf> {
        unreachable!("{UNUSED}")
    }

    fn path_for_auxiliary_executable(&self, _: &str) -> Result<PathBuf> {
        unreachable!("{UNUSED}")
    }

    fn set_cursor_style(&self, _: CursorStyle) {}

    fn hide_cursor_until_mouse_moves(&self) {}

    fn is_cursor_visible(&self) -> bool {
        true
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        false
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        None
    }

    fn write_to_clipboard(&self, _: ClipboardItem) {}

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_from_primary(&self) -> Option<ClipboardItem> {
        None
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn write_to_primary(&self, _: ClipboardItem) {}

    #[cfg(target_os = "macos")]
    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        None
    }

    #[cfg(target_os = "macos")]
    fn write_to_find_pasteboard(&self, _: ClipboardItem) {}

    fn write_credentials(&self, _: &str, _: &str, _: &[u8]) -> Task<Result<()>> {
        unreachable!("{UNUSED}")
    }

    fn read_credentials(&self, _: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        unreachable!("{UNUSED}")
    }

    fn delete_credentials(&self, _: &str) -> Task<Result<()>> {
        unreachable!("{UNUSED}")
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(Layout)
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        Rc::new(DummyKeyboardMapper)
    }

    fn on_keyboard_layout_change(&self, _: Box<dyn FnMut()>) {}
}

/// An empty root view, for the platform's own test.
struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        gpui_kit::div()
    }
}

/// The platform keeps the tests inside the process: what the app hands the
/// desktop goes nowhere, and a window's geometry lives in the window.
#[test]
fn the_recording_platform_keeps_the_desktop_out_of_reach() {
    use raw_window_handle::{HandleError, HasDisplayHandle as _, HasWindowHandle as _};

    let mut app = AccessKitApp::new();
    let window = app.open(|_, _| Blank);
    app.update(|cx| {
        assert_eq!(cx.active_window(), Some(window.into()));
        assert_eq!(cx.window_appearance(), WindowAppearance::Dark);
        assert!(cx.primary_display().is_none());
        assert!(cx.is_cursor_visible());
        assert!(!cx.can_select_mixed_files_and_dirs());
        let layout = cx.keyboard_layout();
        assert_eq!((layout.id(), layout.name()), ("us", "English (US)"));
        cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
        assert!(cx.read_from_clipboard().is_none());
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            cx.write_to_primary(ClipboardItem::new_string("selected".into()));
            assert!(cx.read_from_primary().is_none());
        }
        cx.set_menus(Vec::new());
        cx.set_dock_menu(Vec::new());
        cx.activate(true);
        cx.hide();
        cx.hide_other_apps();
        cx.unhide_other_apps();
        cx.restart();
        cx.quit();
        assert_eq!(cx.active_window(), Some(window.into()), "the window stays");
    });
    app.update_window(window, |_, window, cx| {
        assert!(matches!(
            window.window_handle(),
            Err(HandleError::NotSupported)
        ));
        assert!(matches!(
            window.display_handle(),
            Err(HandleError::NotSupported)
        ));
        assert!(window.gpu_specs().is_none());
        window.on_window_should_close(cx, |_, _| true);
        // A prompt is the app's to draw, inside the window.
        let mut answer = window.prompt(PromptLevel::Info, "Saved", None, &["OK"], cx);
        assert!(matches!(answer.try_recv(), Ok(None)));
        window.resize(size(px(640.0), px(480.0)));
        window.toggle_fullscreen();
        assert!(window.is_fullscreen());
        window.toggle_fullscreen();
        window.minimize_window();
        window.zoom_window();
        window.activate_window();
        assert!(!window.is_fullscreen());
        assert_eq!(
            window.window_bounds(),
            WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(640.0), px(480.0))
            ))
        );
    });
}
