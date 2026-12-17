//! The application window that owns a reader, including a reader hosted
//! inside the profile's workspace. Book routing uses the OS window's id.

use std::{io, rc::Rc};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, Entity, Global, Subscription, Window, WindowHandle,
    WindowId,
};
use lt_layout::LayoutStore;
use lt_ui::{dock::DockHost, reader::ReaderView};

use crate::book_open::{Opening, ReaderLaunch};

/// The profile has one workspace writer. Additional book windows and
/// measurement windows open as independent readers.
struct Workspace {
    window: ReaderWindow,
    host: Entity<DockHost>,
    reader: Entity<ReaderView>,
    _closed: Subscription,
    _quit: Subscription,
}

impl Global for Workspace {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReaderWindow(AnyWindowHandle);

impl ReaderWindow {
    /// Resolves a reader from a window even while that window is borrowed
    /// by the palette, the recent-books panel or a key handler.
    pub fn from_window(handle: AnyWindowHandle, cx: &App) -> Option<Self> {
        let window = Self(handle);
        (window.direct().is_some() || window.workspace(cx).is_some()).then_some(window)
    }

    /// A floating tool window acts on its workspace's reader.
    pub fn active(cx: &App) -> Option<Self> {
        let active = cx.active_window()?;
        Self::from_window(active, cx).or_else(|| {
            let slot = cx.try_global::<Workspace>()?;
            slot.host
                .read(cx)
                .owns_window(active)
                .then_some(slot.window)
        })
    }

    pub fn window_id(self) -> WindowId {
        self.0.window_id()
    }

    pub fn direct(self) -> Option<WindowHandle<ReaderView>> {
        self.0.downcast()
    }

    fn workspace(self, cx: &App) -> Option<&Workspace> {
        cx.try_global::<Workspace>()
            .filter(|slot| slot.window == self)
    }

    pub fn read(self, cx: &App) -> gpui_kit::Result<&ReaderView> {
        if let Some(slot) = self.workspace(cx) {
            return Ok(slot.reader.read(cx));
        }
        self.direct()
            .ok_or_else(|| io::Error::other("the workspace reader window closed"))?
            .read(cx)
    }

    pub fn update<R>(
        self,
        cx: &mut impl AppContext,
        update: impl FnOnce(&mut ReaderView, &mut Window, &mut Context<ReaderView>) -> R,
    ) -> gpui_kit::Result<R> {
        self.0.update(cx, |root, window, cx| {
            let reader = match self.workspace(cx) {
                Some(slot) => slot.reader.clone(),
                None => root
                    .downcast::<ReaderView>()
                    .map_err(|_| io::Error::other("the reader window changed"))?,
            };
            Ok(reader.update(cx, |reader, cx| update(reader, window, cx)))
        })?
    }

    /// Installs the next book's reader in the same window. The DockHost,
    /// its panels and the workspace stay mounted.
    pub fn replace_view(
        self,
        window: &mut Window,
        cx: &mut App,
        build: impl FnOnce(&mut Window, &mut Context<ReaderView>) -> ReaderView,
    ) {
        let Some(host) = self.workspace(cx).map(|slot| slot.host.clone()) else {
            window.replace_root(cx, build);
            return;
        };
        let reader = cx.new(|cx| build(window, cx));
        install(&host, &reader, cx);
        cx.global_mut::<Workspace>().reader = reader;
    }

    #[cfg(test)]
    pub fn root(self, cx: &mut App) -> gpui_kit::Result<Entity<ReaderView>> {
        if let Some(slot) = self.workspace(cx) {
            return Ok(slot.reader.clone());
        }
        self.direct()
            .ok_or_else(|| io::Error::other("the workspace reader window closed"))?
            .root(cx)
    }

    #[cfg(test)]
    pub fn dock_host(self, cx: &App) -> Option<&Entity<DockHost>> {
        self.workspace(cx).map(|workspace| &workspace.host)
    }
}

impl From<WindowHandle<ReaderView>> for ReaderWindow {
    fn from(window: WindowHandle<ReaderView>) -> Self {
        Self(window.into())
    }
}

impl From<ReaderWindow> for AnyWindowHandle {
    fn from(window: ReaderWindow) -> Self {
        window.0
    }
}

pub(crate) fn available_workspace(launch: &ReaderLaunch, cx: &App) -> Option<LayoutStore> {
    if cx.try_global::<Workspace>().is_some() {
        return None;
    }
    launch
        .profile()
        .map(|profile| LayoutStore::new(crate::import::profile_target(profile).layouts_dir()))
}

/// Mounts the profile's active workspace in the first reader window.
pub(crate) fn open_workspace(
    launch: &ReaderLaunch,
    opening: Opening,
    store: LayoutStore,
    cx: &mut App,
) -> gpui_kit::Result<ReaderWindow> {
    let host = cx.new(|cx| DockHost::for_reader(store, cx));
    host.update(cx, |host, cx| host.open(cx));
    let handle = {
        let host = host.read(cx);
        host.main_window()
            .and_then(|id| host.window_handle(id))
            .ok_or_else(|| {
                io::Error::other(
                    host.notice()
                        .unwrap_or("could not open the workspace reader"),
                )
            })?
    };
    let window = ReaderWindow(handle);
    let reader = handle.update(cx, |_, window, cx| {
        cx.new(|cx| launch.clone().reader_for(opening, window, cx))
    })?;
    install(&host, &reader, cx);

    let closed = cx.on_window_closed(move |cx, id| {
        if window.window_id() == id {
            cx.remove_global::<Workspace>();
        }
    });
    let quit = cx.on_app_quit(finish_workspace);
    cx.set_global(Workspace {
        window,
        host,
        reader,
        _closed: closed,
        _quit: quit,
    });
    Ok(window)
}

pub(crate) fn finish_workspace(cx: &mut App) -> impl Future<Output = ()> + use<> {
    let host = cx
        .try_global::<Workspace>()
        .map(|workspace| workspace.host.clone());
    let saving = host.map(|host| host.update(cx, DockHost::finish_saving));
    async move {
        if let Some(saving) = saving {
            saving.await;
        }
    }
}

fn install(host: &Entity<DockHost>, reader: &Entity<ReaderView>, cx: &mut App) {
    reader.update(cx, |reader, _| reader.set_dock_hosted());
    let focus = reader.read(cx).page_focus();
    host.update(cx, |host, cx| {
        host.set_main_view(reader.clone().into(), focus, cx);
        let entering = reader.downgrade();
        host.on_enter_main_view(Rc::new(move |direction, window, cx| {
            let _ = entering.update(cx, |reader, cx| reader.enter_regions(direction, window, cx));
        }));
        let slider = reader.downgrade();
        host.on_auto_hide_mode(
            Rc::new(move |mode, cx| {
                let _ = slider.update(cx, |reader, cx| reader.set_auto_hide_mode(Some(mode), cx));
            }),
            cx,
        );
    });
}
