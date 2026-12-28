//! One window: the tree, the tabs, the title and status bars, and the actions that span them.
//! Also which window a folder opens in, and the session all the windows share.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{prelude::FluentBuilder as _, *};
use subwy_project::{
    finder::DoubleShift,
    folders::Folders,
    index::{self, FileIndex},
    network::{Network, Way},
    paths,
    places::{Place, Places},
    session, watch,
};

use crate::{
    editor_tabs::{CodeCopied, EditorTabs, Jumping, TabsChanged},
    empty_state,
    finder::{self, Finder, FinderEvent},
    keymap::{
        Back, CloseSettings, CloseTab, Collapse, CopyFileName, CopyPath, CopyRelativePath, Expand,
        FindBacklinks, FocusEditor, FocusTree, Forward, GoToLine, NewTerminal, NewWindow, NextTab,
        Open, OpenFolder, OpenSettings, PrevTab, Quit, RecentFiles, ReopenClosedTab,
        RevealInFinder, Save, SelectNext, SelectPrev, ShowLocalHistory, ToggleFinder,
        ToggleFocusMode, TogglePreview, ToggleSearch, ToggleTerminal, WORKSPACE, ZoomIn, ZoomOut,
        ZoomReset,
    },
    local_history::{self, HistoryEvent, LocalHistory},
    project_panel::{DraggedItems, FileEvent, PanelEvent, ProjectPanel, ResizeDrag},
    search_panel::{self, SearchEvent, SearchPanel},
    settings_view::{self, SettingsView},
    status_bar::{self, COPIED_FOR, Copied, FADE, Status},
    terminal_tabs::{TerminalTabs, TerminalTabsEvent},
    theme::{self, ZOOM_STEPS, c, size, z},
    title_bar,
};

/// What to do once unsaved changes may be dropped.
#[derive(Clone, Copy)]
enum AfterDiscard {
    Quit,
    CloseWindow,
}

/// What floats over the window: the file finder, the folder search or Local History, one at a time.
enum OverlayView {
    Finder(Entity<Finder>),
    Search(Entity<SearchPanel>),
    History(Entity<LocalHistory>),
}

/// The items a copy action copies, relative to the window, and the editor's selected lines.
type CopySource = (Vec<PathBuf>, Option<(u32, u32)>);

/// The Settings dialog and where focus goes back when it closes.
struct SettingsDialog {
    view: Entity<SettingsView>,
    return_focus: Option<FocusHandle>,
    _subscription: Subscription,
}

/// What the gap above the terminal drags; the terminal resizes as it moves.
struct TerminalResize;

/// Dragging the gap between the two sides of a split editor.
struct PaneResize;

/// The shells under the editor, kept while hidden so they survive Alt+F12.
struct Terminal {
    view: Entity<TerminalTabs>,
    visible: bool,
    _subscription: Subscription,
}

struct Overlay {
    view: OverlayView,
    /// Where focus goes back when the overlay closes without opening a file.
    return_focus: Option<FocusHandle>,
    _subscription: Subscription,
}

/// What focus mode (Cmd+Shift+F12) hid, to show again when it ends.
#[derive(Clone, Copy)]
struct FocusMode {
    tree: bool,
    terminal: bool,
}

/// How many files Cmd+E remembers, as IntelliJ's Recent Files does.
const RECENT_FILES: usize = 50;

pub struct Workspace {
    panel: Option<Entity<ProjectPanel>>,
    /// The editor, or its left side when split.
    tabs: Entity<EditorTabs>,
    /// The right side when the editor is split in two (a file dropped on its right half).
    split: Option<Entity<EditorTabs>>,
    /// The keys and opened files go to the right side: it had focus last.
    right_active: bool,
    /// The left side's share of the editor's width while split, dragged from the gap between.
    split_ratio: f32,
    tree_visible: bool,
    focus_mode: Option<FocusMode>,
    terminal: Option<Terminal>,
    /// The terminal's height at 100% zoom, dragged from the gap above it.
    terminal_height: f32,
    overlay: Option<Overlay>,
    /// The Settings dialog (Cmd+,), over everything else.
    settings: Option<SettingsDialog>,
    copied: Option<Copied>,
    copy_seq: u64,
    /// One per folder; dropping them stops watching.
    _watchers: Vec<watch::Watcher>,
    /// The finder's file list from the last walk of the folders, shown at once when it opens.
    file_index: Option<Arc<FileIndex>>,
    /// Files came or went since that walk began, so the next finder walks again.
    file_index_stale: bool,
    file_index_walk: Task<()>,
    /// Writes the session a moment after the last change.
    save_task: Task<()>,
    /// Which of the recent folders the empty window has selected.
    recent_selected: usize,
    window: AnyWindowHandle,
    /// The active file the tree last moved to, so it follows only real switches.
    followed: Option<PathBuf>,
    /// The files that were active, latest first: what Cmd+E lists.
    recent_files: Vec<PathBuf>,
    /// Where the caret jumped from: what Back (Cmd+[) and Forward (Cmd+]) go through.
    places: Places,
    double_shift: DoubleShift,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// Every open window's workspace and what it last saved, plus the recent folders, which all
/// windows share. The session file is written from here, so no window reads another while saving.
#[derive(Default)]
struct Windows {
    open: Vec<OpenWindow>,
    /// Folders opened before, newest first; the empty window offers them.
    recent: Vec<PathBuf>,
}

impl Global for Windows {}

struct OpenWindow {
    handle: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    saved: Option<session::WindowState>,
}

/// Set by the offscreen UI checks: windows subwy opens itself then stay off screen and never take
/// focus, and no file is handed to another app.
pub struct OffscreenWindows;

impl Global for OffscreenWindows {}

/// Opens `path` (on disk) in the app macOS opens it with, as a double click in Finder does.
pub(crate) fn open_with_system(path: &Path, cx: &App) {
    if !cx.has_global::<OffscreenWindows>() {
        cx.open_with_system(path);
    }
}

/// How far each new window sits from the last one.
const CASCADE: f32 = 25.;

/// Reads the shared part of the session: the zoom and the recent folders.
pub fn init(cx: &mut App) {
    let saved = session::load(&session::default_path());
    theme::set_zoom(if saved.zoom == 0 { 100 } else { saved.zoom }, cx);
    cx.set_global(Windows {
        open: Vec::new(),
        recent: saved.recent,
    });
}

/// The first windows: one for each of `paths` (folders, or files to open in their folder), or else
/// the windows open when subwy last quit, or else an empty one.
pub fn open_at_start(paths: Vec<PathBuf>, cx: &mut App) -> Task<()> {
    cx.spawn(async move |cx| {
        // Wait for each window to register before choosing where the next file goes.
        let mut opened = false;
        for path in paths {
            opened |= cx.update(|cx| open_path(&path, cx)).await.is_some();
        }
        if !opened && cx.update(|cx| crate::settings(cx).reopen_windows) {
            for root in session::load(&session::default_path())
                .windows
                .into_iter()
                .filter_map(|w| w.root)
                .filter(|root| root.is_dir())
            {
                cx.update(|cx| open_path(&root, cx)).await;
            }
        }
        if cx.update(|cx| live_windows(cx).is_empty()) {
            cx.update(open_empty_window).await;
        }
    })
}

/// Opens a folder, or a file inside its folder, as subwy does for a path from the command line or
/// Finder: in the window that already has it, else in an empty window, else in a new one.
/// Returns the window it used.
pub fn open_path(path: &Path, cx: &mut App) -> Task<Option<AnyWindowHandle>> {
    let Ok(path) = std::fs::canonicalize(path) else {
        return Task::ready(None);
    };
    let (root, file) = if path.is_dir() {
        (path, None)
    } else {
        (
            path.parent()
                .expect("canonical file has parent")
                .to_path_buf(),
            Some(path),
        )
    };
    let empty = live_windows(cx)
        .into_iter()
        .find(|(_, workspace)| workspace.read(cx).panel.is_none())
        .map(|(handle, _)| handle);
    open_in(root, file, empty, cx)
}

/// Opens `root` chosen in `from` (Cmd+O, a recent folder): an empty window takes it itself, a
/// window with a folder leaves its own and opens a new one. Returns the window it used.
pub fn open_folder_from(
    root: PathBuf,
    from: AnyWindowHandle,
    cx: &mut App,
) -> Task<Option<AnyWindowHandle>> {
    let empty = live_windows(cx)
        .into_iter()
        .find(|(handle, workspace)| *handle == from && workspace.read(cx).panel.is_none())
        .map(|(handle, _)| handle);
    open_in(root, None, empty, cx)
}

/// Opens an empty window (File > New Window).
pub fn open_empty_window(cx: &mut App) -> Task<Option<AnyWindowHandle>> {
    open_window(None, None, cx)
}

/// A window already showing `root` (for a file, the window whose folder holds it) comes forward;
/// otherwise `empty` takes the folder, or a new window opens.
fn open_in(
    root: PathBuf,
    file: Option<PathBuf>,
    empty: Option<AnyWindowHandle>,
    cx: &mut App,
) -> Task<Option<AnyWindowHandle>> {
    let showing = live_windows(cx)
        .into_iter()
        .filter_map(|(handle, workspace)| {
            let folders = workspace.read(cx).folders(cx)?;
            // The deepest folder wins when one open folder sits inside another.
            let depth = folders
                .roots()
                .iter()
                .filter(|open| match &file {
                    Some(file) => file.starts_with(open),
                    None => **open == root,
                })
                .map(|open| open.components().count())
                .max()?;
            Some((depth, handle, workspace))
        })
        .max_by_key(|(depth, ..)| *depth)
        .map(|(_, handle, workspace)| (handle, workspace, false));
    let target = showing.or_else(|| {
        let handle = empty?;
        let workspace = live_windows(cx).into_iter().find(|(h, _)| *h == handle)?.1;
        Some((handle, workspace, true))
    });
    let Some((handle, workspace, take_root)) = target else {
        return open_window(Some(root), file, cx);
    };
    let background =
        cx.has_global::<OffscreenWindows>() || std::env::var_os("SUBWY_BACKGROUND").is_some();
    let result = handle
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                if take_root {
                    workspace.set_root(root, window, cx);
                }
                if let Some(file) = file {
                    workspace.open_file(&file, window, cx);
                }
            });
            if !background {
                window.activate_window();
            }
        })
        .ok();
    Task::ready(result.map(|_| handle))
}

/// Opens a new window on `root` (or an empty one) with `file` open in it.
fn open_window(
    root: Option<PathBuf>,
    file: Option<PathBuf>,
    cx: &mut App,
) -> Task<Option<AnyWindowHandle>> {
    let offscreen = cx.has_global::<OffscreenWindows>();
    let first_size = size(px(1280.), px(800.));
    let bounds = if offscreen {
        Bounds::new(point(px(-10000.), px(-10000.)), first_size)
    } else {
        // Each new window steps down from the last one so none hides another exactly.
        let last = live_windows(cx).last().map(|(handle, _)| *handle);
        match last.and_then(|h| h.update(cx, |_, window, _| window.bounds()).ok()) {
            Some(last) => Bounds::new(last.origin + point(px(CASCADE), px(CASCADE)), last.size),
            None => Bounds::centered(None, first_size, cx),
        }
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("subwy".into()),
            appears_transparent: true,
            traffic_light_position: Some(title_bar::traffic_lights()),
        }),
        window_min_size: Some(size(px(640.), px(400.))),
        focus: !offscreen,
        ..Default::default()
    };
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| {
            let mut workspace = Workspace::new(window, cx);
            if let Some(root) = root {
                workspace.set_root(root, window, cx);
            }
            if let Some(file) = file {
                workspace.open_file(&file, window, cx);
            }
            workspace
        })
    });
    cx.spawn(async move |_| match opened.await {
        Ok((handle, _)) => Some(handle),
        Err(err) => {
            eprintln!("subwy: could not open a window: {err}");
            None
        }
    })
}

/// The windows still open, oldest first.
fn live_windows(cx: &App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
    let open = cx.windows();
    cx.try_global::<Windows>()
        .map(|windows| {
            windows
                .open
                .iter()
                .filter(|w| open.contains(&w.handle))
                .filter_map(|w| Some((w.handle, w.workspace.upgrade()?)))
                .collect()
        })
        .unwrap_or_default()
}

/// The zoom changed in the Settings dialog: the session keeps it, as with Cmd+= and Cmd+-.
pub fn zoom_changed(cx: &mut App) {
    if let Some((_, workspace)) = live_windows(cx).into_iter().next() {
        workspace.update(cx, |workspace, cx| workspace.schedule_save(cx));
    }
    cx.refresh_windows();
}

/// The settings changed (the Settings dialog): every window shows them at once.
pub fn settings_changed(cx: &mut App) {
    theme::settings_changed(cx);
    for (handle, workspace) in live_windows(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.apply_settings(window, cx))
        });
    }
    cx.refresh_windows();
}

/// A window closed while others stay open drops out of the session. The app does not call this
/// for the last one, so subwy quits with that window still in the session and reopens it next time.
pub fn window_closed(id: WindowId, cx: &mut App) {
    cx.default_global::<Windows>()
        .open
        .retain(|w| w.handle.window_id() != id);
    write_session(cx);
}

fn write_session(cx: &App) {
    let Some(windows) = cx.try_global::<Windows>() else {
        return;
    };
    let saved = session::Session {
        windows: windows
            .open
            .iter()
            .filter_map(|w| w.saved.clone())
            .filter(|w| w.root.is_some())
            .collect(),
        zoom: cx.try_global::<theme::Zoom>().map_or(100, |z| z.0),
        recent: windows.recent.clone(),
    };
    if let Err(err) = session::save(&session::default_path(), &saved) {
        eprintln!("subwy: session not saved: {err}");
    }
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tabs = cx.new(|cx| EditorTabs::new(Folders::single(PathBuf::new()), cx));
        let subscriptions = vec![
            cx.subscribe(&tabs, |_, _, _: &TabsChanged, cx| cx.notify()),
            cx.subscribe(&tabs, |this, _, CodeCopied(code), cx| {
                this.show_copied(code.clone(), "Copied code", cx)
            }),
            cx.on_app_quit(|this, cx| {
                if crate::settings(cx).auto_save {
                    this.save_edited_now(cx);
                }
                this.save_session(cx);
                async {}
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::apply_appearance(Some(window), cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() && crate::settings(cx).auto_save {
                    this.save_edited(window, cx);
                }
            }),
        ];
        // The close button asks first when tabs have unsaved changes.
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                this.confirm_discard(AfterDiscard::CloseWindow, window, cx)
            })
            .unwrap_or(true)
        });
        // With no folder open, the window itself takes the keys (recent folders).
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let handle = window.window_handle();
        let workspace = cx.entity().downgrade();
        cx.default_global::<Windows>().open.push(OpenWindow {
            handle,
            workspace,
            saved: None,
        });
        Self {
            panel: None,
            tabs,
            split: None,
            right_active: false,
            split_ratio: 0.5,
            tree_visible: true,
            focus_mode: None,
            terminal: None,
            terminal_height: size::TERMINAL_HEIGHT,
            overlay: None,
            settings: None,
            copied: None,
            copy_seq: 0,
            _watchers: Vec::new(),
            file_index: None,
            file_index_stale: true,
            file_index_walk: Task::ready(()),
            save_task: Task::ready(()),
            recent_selected: 0,
            window: handle,
            followed: None,
            recent_files: Vec::new(),
            places: Places::default(),
            double_shift: DoubleShift::default(),
            focus_handle,
            _subscriptions: subscriptions,
        }
    }

    /// Recent folders that still exist, as the empty window lists them.
    fn recent_shown(&self, cx: &App) -> Vec<PathBuf> {
        cx.try_global::<Windows>()
            .map(|w| w.recent.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|r| r.is_dir())
            .take(empty_state::SHOWN_RECENT)
            .cloned()
            .collect()
    }

    fn open_recent(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(root) = self.recent_shown(cx).get(index).cloned() {
            let from = self.window;
            // After this update: choosing the window reads every workspace, this one included.
            cx.defer(move |cx| {
                open_folder_from(root, from, cx).detach();
            });
        }
    }

    /// The arrows on the empty window's map: along a line and across to the next.
    fn move_recent(&mut self, way: Way, cx: &mut Context<Self>) {
        let recent = self.recent_shown(cx);
        if let Some(last) = recent.len().checked_sub(1) {
            self.recent_selected = Network::new(&recent).step(self.recent_selected.min(last), way);
            cx.notify();
        }
    }

    /// Opens `root` in this window, with the folders it had beside it when subwy last saved.
    pub fn set_root(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let saved = session::load(&session::default_path())
            .window(&root)
            .cloned();
        let mut roots = vec![root.clone()];
        if let Some(saved) = &saved {
            roots.extend(saved.folders.iter().filter(|f| f.is_dir()).cloned());
        }
        session::remember(&mut cx.default_global::<Windows>().recent, root);
        self.show_folders(Folders::new(roots), saved, window, cx);
    }

    /// Adds a folder to this window (Cmd+O's This Window, the tree's Add Folder…).
    pub fn add_folder(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folders) = self.folders(cx) else {
            return self.set_root(root, window, cx);
        };
        if folders.roots().contains(&root) {
            return;
        }
        let mut roots = folders.roots().to_vec();
        roots.push(root.clone());
        session::remember(&mut cx.default_global::<Windows>().recent, root);
        self.show_folders(Folders::new(roots), None, window, cx);
    }

    /// A folder row's Remove from Window. The last folder stays, and so does one with unsaved tabs.
    fn remove_folder(&mut self, rel: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folders) = self.folders(cx) else {
            return;
        };
        let Some(abs) = folders.absolute(rel) else {
            return;
        };
        if self
            .sides()
            .iter()
            .any(|side| side.read(cx).unsaved_under(rel))
        {
            self.pane().clone().update(cx, |tabs, cx| {
                tabs.error = Some(format!(
                    "Save or close the changed files in {} first",
                    paths::relative(rel)
                ));
                cx.notify();
            });
            return;
        }
        let roots: Vec<PathBuf> = folders
            .roots()
            .iter()
            .filter(|root| **root != abs)
            .cloned()
            .collect();
        if !roots.is_empty() {
            self.show_folders(Folders::new(roots), None, window, cx);
        }
    }

    /// Shows `folders` in this window: a new tree, the tabs moved to the new paths (or opened from
    /// `saved`), the folders watched. Changing the folders keeps what the tree had open.
    fn show_folders(
        &mut self,
        folders: Folders,
        saved: Option<session::WindowState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A finder or search still open looks at the old folders.
        self.overlay = None;
        // The old tree's open folders and selection, on disk, to carry over.
        let before = self.panel.as_ref().map(|panel| {
            let panel = panel.read(cx);
            let old = panel.folders();
            let on_disk = |rel: &Path| old.absolute(rel);
            let mut expanded: Vec<PathBuf> = panel
                .expanded_dirs()
                .iter()
                .filter_map(|rel| on_disk(rel))
                .collect();
            // A lone folder is always open; it stays open as one of several.
            if !old.several() {
                expanded.push(old.first().to_path_buf());
            }
            let selected = panel.selected().and_then(on_disk);
            let had_focus = panel.focus_handle(cx).contains_focused(window, cx);
            (expanded, selected, panel.width, had_focus)
        });
        let panel = cx.new(|cx| ProjectPanel::new(folders.clone(), cx));
        self._subscriptions.push(cx.subscribe_in(
            &panel,
            window,
            |this, panel, event: &PanelEvent, window, cx| match event {
                PanelEvent::Open { path, pass_through } => {
                    let pass_through = *pass_through;
                    this.open_here(path, None, pass_through, window, cx);
                    if !pass_through {
                        this.focus_editor_area(window, cx);
                    }
                }
                PanelEvent::Locate => {
                    if let Some(file) = this.active_file(cx) {
                        panel.update(cx, |panel, cx| panel.reveal(&file, cx));
                    }
                    panel.read(cx).focus_handle(cx).focus(window, cx);
                }
                PanelEvent::Hide => {
                    this.show_tree(false, cx);
                    this.focus_editor_area(window, cx);
                    cx.notify();
                }
                PanelEvent::AddFolder => this.ask_for_folder(window, cx),
                PanelEvent::RemoveFolder(rel) => this.remove_folder(&rel.clone(), window, cx),
                PanelEvent::Copied { text, label } => this.show_copied(text.clone(), label, cx),
                PanelEvent::OpenTerminal(rel) => this.open_terminal_in(&rel.clone(), window, cx),
            },
        ));
        self._subscriptions.push(cx.subscribe_in(
            &panel,
            window,
            |this, _, event: &FileEvent, window, cx| match event {
                FileEvent::Renamed { from, to } => {
                    for side in this.sides() {
                        side.update(cx, |tabs, cx| tabs.renamed(from, to, window, cx));
                    }
                }
                FileEvent::Trashed { path } => {
                    for side in this.sides() {
                        side.update(cx, |tabs, cx| tabs.trashed(path, window, cx));
                    }
                }
            },
        ));
        if self.panel.is_some() {
            for side in self.sides() {
                side.update(cx, |tabs, cx| tabs.set_folders(folders.clone(), window, cx));
            }
        } else {
            self.tabs = self.new_side(folders.clone(), window, cx);
        }
        self._subscriptions
            .push(cx.observe(&panel, |this, _, cx| this.schedule_save(cx)));
        if before.as_ref().is_none_or(|(.., had_focus)| *had_focus) {
            panel.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.panel = Some(panel.clone());
        self.followed = None;
        self.recent_files.clear();
        self.places = Places::default();
        self.recent_selected = 0;
        // What the Window menu and the Dock list this window as.
        window.set_window_title(folders.name());
        self.watch(&folders, window, cx);
        // The terminal comes back as it was left. A folder without one has it open from the start
        // (the user asked for it on by default, and the settings can turn it off). Focus stays in
        // the tree.
        match saved.as_ref().and_then(|s| s.terminal.as_ref()) {
            Some(state) if self.terminal.is_none() => {
                let started = self.start_terminal(
                    &state.folders(folders.first()),
                    &state.names,
                    state.active,
                    window,
                    cx,
                );
                if let Some(terminal) = self.terminal.as_mut().filter(|_| started) {
                    terminal.visible = state.visible;
                }
            }
            _ if crate::settings(cx).terminal_on_start => {
                self.show_terminal(None, window, cx);
            }
            _ => {}
        }
        if let Some((expanded, selected, width, _)) = before {
            let expanded: Vec<PathBuf> = expanded
                .iter()
                .filter_map(|abs| folders.relative(abs))
                .collect();
            let selected = selected.and_then(|abs| folders.relative(&abs));
            panel.update(cx, |panel, cx| {
                panel.restore(&expanded, selected, cx);
                panel.width = width;
            });
        } else if let Some(saved) = saved {
            // A folder that had a window when subwy last saved comes back as it was left.
            panel.update(cx, |panel, cx| {
                panel.restore(&saved.expanded, saved.selected.clone(), cx);
                panel.width = saved.tree_width.unwrap_or(panel.width);
            });
            self.terminal_height = saved.terminal_height.unwrap_or(self.terminal_height);
            self.tabs.update(cx, |tabs, cx| {
                tabs.restore(&saved.tabs, saved.active_tab, window, cx);
                if saved.preview {
                    tabs.toggle_preview(cx);
                }
            });
            if !saved.split_tabs.is_empty() {
                let right = self.right_side(window, cx);
                right.update(cx, |tabs, cx| {
                    tabs.restore(&saved.split_tabs, saved.split_active, window, cx)
                });
            }
        }
        self.schedule_save(cx);
        cx.notify();
    }

    /// Asks for a folder to add to this window.
    fn ask_for_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(root) = paths
                .into_iter()
                .next()
                .and_then(|p| std::fs::canonicalize(p).ok())
            else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| this.add_folder(root, window, cx));
        })
        .detach();
    }

    /// The side the keys and opened files go to: the right one while it had focus last.
    fn pane(&self) -> &Entity<EditorTabs> {
        match (&self.split, self.right_active) {
            (Some(right), true) => right,
            _ => &self.tabs,
        }
    }

    /// The editor's sides: the left (or only) one, then the right while split.
    fn sides(&self) -> Vec<Entity<EditorTabs>> {
        std::iter::once(self.tabs.clone())
            .chain(self.split.clone())
            .collect()
    }

    /// A side of the editor, its events followed.
    fn new_side(
        &mut self,
        folders: Folders,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorTabs> {
        let focus_mode = self.focus_mode.is_some();
        let side = cx.new(|cx| {
            let mut tabs = EditorTabs::new(folders, cx);
            tabs.focus_mode = focus_mode;
            tabs
        });
        let id = side.entity_id();
        let focus = side.read(cx).focus_handle(cx);
        self._subscriptions.extend([
            cx.subscribe(&side, |this, _, _: &TabsChanged, cx| {
                this.close_empty_side(cx);
                this.remember_active_file(cx);
                this.track_place(cx);
                this.follow_active_file(cx);
                this.schedule_save(cx);
                cx.notify();
            }),
            cx.subscribe(&side, |this, _, CodeCopied(code), cx| {
                this.show_copied(code.clone(), "Copied code", cx)
            }),
            cx.subscribe(&side, |this, _, _: &Jumping, _| this.places.jumping()),
            // Whichever side is clicked or typed in takes what opens next.
            cx.on_focus_in(&focus, window, move |this, _, cx| {
                this.right_active = this.split.as_ref().is_some_and(|r| r.entity_id() == id);
                cx.notify();
            }),
        ]);
        side
    }

    /// The split's right side, made (empty) when the editor is not split yet.
    fn right_side(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<EditorTabs> {
        if let Some(right) = &self.split {
            return right.clone();
        }
        let Some(folders) = self.folders(cx) else {
            return self.tabs.clone();
        };
        let right = self.new_side(folders, window, cx);
        self.split = Some(right.clone());
        right
    }

    /// A side that has lost its last tab goes, and the other takes the whole editor.
    fn close_empty_side(&mut self, cx: &mut Context<Self>) {
        let Some(right) = self.split.clone() else {
            return;
        };
        if self.tabs.read(cx).is_empty() {
            // The right side moves over, and with it the button that shows a hidden tree.
            let hidden = !self.tree_visible;
            right.update(cx, |tabs, _| tabs.tree_hidden = hidden);
            self.tabs = right;
        } else if !right.read(cx).is_empty() {
            return;
        }
        self.split = None;
        self.right_active = false;
    }

    /// Opens `path` (at a line and column) on the side that has it, or else on the active side.
    fn open_here(
        &mut self,
        path: &Path,
        at: Option<(u32, u32)>,
        pass_through: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(right) = &self.split {
            if right.read(cx).holds(path) {
                self.right_active = true;
            } else if self.tabs.read(cx).holds(path) {
                self.right_active = false;
            }
        }
        self.pane().clone().update(cx, |tabs, cx| match at {
            Some(at) => tabs.open_at(path, at, window, cx),
            None => tabs.open(path, pass_through, window, cx),
        });
    }

    /// Files dropped on a side of the editor open on it; dropped on the right half of an editor
    /// not split yet, they split it. A file open on the other side moves over (one file, one
    /// side), unless it has unsaved edits there, where it is shown instead.
    fn drop_into(
        &mut self,
        right: bool,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folders = self.folders(cx);
        let mut external = Vec::new();
        for path in paths {
            match folders.as_ref().and_then(|folders| folders.relative(path)) {
                Some(rel) if path.is_file() => {
                    let other = match right {
                        true => Some(self.tabs.clone()),
                        false => self.split.clone(),
                    };
                    let kept = other.is_some_and(|other| {
                        other.update(cx, |tabs, cx| tabs.release(&rel, window, cx))
                    });
                    if kept {
                        self.open_here(&rel, None, false, window, cx);
                        continue;
                    }
                    let side = match right {
                        true => self.right_side(window, cx),
                        false => self.tabs.clone(),
                    };
                    self.right_active = right && self.split.is_some();
                    side.update(cx, |tabs, cx| tabs.open(&rel, false, window, cx));
                }
                // A folder of this window: nothing to open.
                Some(_) => {}
                None => external.push(path.clone()),
            }
        }
        if !external.is_empty() {
            // Wait for the first window to register before opening its other files.
            cx.spawn(async move |_, cx| {
                for path in external {
                    cx.update(|cx| open_path(&path, cx)).await;
                }
            })
            .detach();
        }
        if self.panel.is_some() {
            self.focus_editor_area(window, cx);
        }
    }

    /// A drag from Finder brings no mouse move of its own, so after typing GPUI still counts the
    /// keyboard as the last input and takes the pointer to be over nothing: no drop target would
    /// see the drop. One mouse move where the drag is puts the pointer back.
    fn finder_drag_move(
        &mut self,
        event: &DragMoveEvent<ExternalPaths>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !window.last_input_was_keyboard() {
            return;
        }
        let position = event.event.position;
        window.defer(cx, move |window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
        });
    }

    /// Files from Finder dropped on the editor: pictures on a Markdown tab are linked there, and
    /// anything else opens.
    fn drop_from_finder(
        &mut self,
        right: bool,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let side = match (&self.split, right) {
            (Some(split), true) => split.clone(),
            _ => self.tabs.clone(),
        };
        let linked = side.update(cx, |tabs, cx| tabs.drop_pictures(paths, window, cx));
        if !linked {
            self.drop_into(right, paths, window, cx);
        } else if self.panel.is_some() {
            self.focus_editor_area(window, cx);
        }
    }

    /// Items dropped on the terminal: their paths are typed at the prompt, as Terminal.app does.
    fn drop_on_terminal(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = &self.terminal else {
            return;
        };
        let words = subwy_project::terminal::shell_words(paths);
        terminal
            .view
            .update(cx, |tabs, cx| tabs.paste_text(&words, cx));
        self.focus_terminal(window, cx);
    }

    /// Opens `file`, an absolute path inside one of the window's folders, in a tab.
    fn open_file(&mut self, file: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rel) = self.folders(cx).and_then(|folders| folders.relative(file)) else {
            return;
        };
        self.open_here(&rel, None, false, window, cx);
    }

    /// Watches the folders; each batch of outside changes refreshes the tree and the open files.
    fn watch(&mut self, folders: &Folders, window: &mut Window, cx: &mut Context<Self>) {
        // Other folders: the list of the old ones is no use, nor a walk of them.
        self.file_index = None;
        self.file_index_stale = true;
        self.file_index_walk = Task::ready(());
        let (tx, rx) = smol::channel::unbounded::<watch::Changes>();
        self._watchers = folders
            .roots()
            .iter()
            .zip(folders.keys())
            .filter_map(|(root, key)| {
                let tx = tx.clone();
                // A watcher reports paths inside its folder; with several, they get its name.
                let prefix = folders.several().then(|| PathBuf::from(key));
                watch::Watcher::new(root, move |mut changes| {
                    if let Some(prefix) = &prefix {
                        for path in changes.dirs.iter_mut().chain(changes.files.iter_mut()) {
                            *path = if path.as_os_str().is_empty() {
                                prefix.clone()
                            } else {
                                prefix.join(&*path)
                            };
                        }
                    }
                    let _ = tx.send_blocking(changes);
                })
                .map_err(|err| eprintln!("subwy: not watching {}: {err}", root.display()))
                .ok()
            })
            .collect();
        // Ends when the watcher (and with it the sender) is dropped for another folder.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(changes) = rx.recv().await {
                let applied = this.update_in(cx, |this, window, cx| {
                    if !changes.dirs.is_empty() {
                        this.file_index_stale = true;
                    }
                    if let Some(panel) = this.panel.clone() {
                        panel.update(cx, |panel, cx| panel.refresh_dirs(&changes.dirs, cx));
                    }
                    for side in this.sides() {
                        side.update(cx, |tabs, cx| {
                            tabs.files_changed(&changes.files, window, cx)
                        });
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Walks the folders again for the finder when files came or went since the last walk (a big
    /// folder takes seconds), and hands the list to the finder if it is open. The finder shows
    /// the last list meanwhile. The walk outlives the finder, so closing it early wastes nothing.
    fn refresh_file_index(&mut self, folders: Folders, cx: &mut Context<Self>) {
        if !self.file_index_stale {
            return;
        }
        // Cleared now, so changes during the walk call for another.
        self.file_index_stale = false;
        self.file_index_walk = cx.spawn(async move |this, cx| {
            let walked = cx
                .background_spawn(async move { index::build_folders(&folders) })
                .await;
            let walked = Arc::new(walked);
            let _ = this.update(cx, |this, cx| {
                this.file_index = Some(walked.clone());
                if let Some(Overlay {
                    view: OverlayView::Finder(finder),
                    ..
                }) = &this.overlay
                {
                    finder.update(cx, |finder, cx| finder.set_index(walked, cx));
                }
            });
        });
    }

    /// Auto-save, when the window loses focus or the terminal takes it: writes the edited tabs that
    /// need no question.
    pub fn save_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_edited_tasks(window, cx)
            .into_iter()
            .for_each(Task::detach);
    }

    /// Auto-save as subwy quits, on both sides of a split.
    pub fn save_edited_now(&mut self, cx: &mut Context<Self>) {
        for side in self.sides() {
            side.update(cx, |tabs, cx| tabs.save_edited_now(cx));
        }
    }

    /// The writes of the edited tabs that need no question, on both sides of a split.
    fn save_edited_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Task<()>> {
        let mut saves = Vec::new();
        for side in self.sides() {
            saves.extend(side.update(cx, |tabs, cx| tabs.save_edited(window, cx)));
        }
        saves
    }

    /// Tabs with unsaved changes on either side.
    fn unsaved_here(&self, cx: &App) -> usize {
        self.sides()
            .iter()
            .map(|side| side.read(cx).tabs_unsaved())
            .sum()
    }

    /// Tabs with unsaved changes that `then` would close: this window's, or every window's.
    fn unsaved(&self, then: AfterDiscard, cx: &App) -> usize {
        let others: usize = match then {
            AfterDiscard::CloseWindow => 0,
            AfterDiscard::Quit => live_windows(cx)
                .iter()
                .filter(|(handle, _)| *handle != self.window)
                .map(|(_, workspace)| workspace.read(cx).unsaved_here(cx))
                .sum(),
        };
        self.unsaved_here(cx) + others
    }

    /// True when nothing would be lost. Otherwise, with auto-save, writes what it can first; asks
    /// about the rest (a file changed on disk, a failed write), and does `then` only if the user
    /// discards it.
    fn confirm_discard(
        &mut self,
        then: AfterDiscard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.unsaved(then, cx) == 0 {
            return true;
        }
        if !crate::settings(cx).auto_save {
            self.ask_discard(then, window, cx);
            return false;
        }
        let mut saves = self.save_edited_tasks(window, cx);
        if matches!(then, AfterDiscard::Quit) {
            for (handle, workspace) in live_windows(cx) {
                if handle == self.window {
                    continue;
                }
                let _ = handle.update(cx, |_, window, cx| {
                    let more = workspace
                        .update(cx, |workspace, cx| workspace.save_edited_tasks(window, cx));
                    saves.extend(more);
                });
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            for save in saves {
                save.await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.unsaved(then, cx) == 0 {
                    match then {
                        AfterDiscard::Quit => cx.quit(),
                        AfterDiscard::CloseWindow => window.remove_window(),
                    }
                } else {
                    this.ask_discard(then, window, cx);
                }
            });
        })
        .detach();
        false
    }

    /// Asks whether to drop the unsaved changes, and does `then` if the user discards them.
    fn ask_discard(&mut self, then: AfterDiscard, window: &mut Window, cx: &mut Context<Self>) {
        let unsaved = self.unsaved(then, cx);
        let detail = if unsaved == 1 {
            "1 file has unsaved changes.".to_string()
        } else {
            format!("{unsaved} files have unsaved changes.")
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "Discard unsaved changes?",
            Some(&detail),
            &["Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update_in(cx, |_, window, cx| match then {
                AfterDiscard::Quit => cx.quit(),
                AfterDiscard::CloseWindow => window.remove_window(),
            });
        })
        .detach();
    }

    /// What reopens next time: the folder, the tree, the tabs.
    fn snapshot(&self, cx: &App) -> session::WindowState {
        let mut saved = session::WindowState::default();
        if let Some(panel) = &self.panel {
            let panel = panel.read(cx);
            let folders = panel.folders();
            saved.root = Some(folders.first().to_path_buf());
            saved.folders = folders.roots()[1..].to_vec();
            saved.expanded = panel.expanded_dirs();
            saved.selected = panel.selected().map(Path::to_path_buf);
            saved.tree_width = Some(panel.width);
        }
        let tabs = self.tabs.read(cx);
        (saved.tabs, saved.active_tab) = tabs.session_tabs(cx);
        saved.preview = tabs.preview_open();
        (saved.split_tabs, saved.split_active) = match &self.split {
            Some(right) => right.read(cx).session_tabs(cx),
            None => (Vec::new(), None),
        };
        saved.terminal = self.terminal.as_ref().map(|terminal| {
            let (tabs, names, active) = terminal.view.read(cx).session(cx);
            session::TerminalState {
                tabs,
                names,
                active,
                visible: terminal.visible,
            }
        });
        saved.terminal_height = Some(self.terminal_height);
        saved
    }

    /// Records this window's state and writes the session with every window in it.
    fn save_session(&self, cx: &mut App) {
        let snapshot = self.snapshot(cx);
        if let Some(entry) = cx
            .default_global::<Windows>()
            .open
            .iter_mut()
            .find(|w| w.handle == self.window)
        {
            entry.saved = Some(snapshot);
        }
        write_session(cx);
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, cx| this.save_session(cx));
        });
    }

    /// The active file goes to the front of the recent files.
    fn remember_active_file(&mut self, cx: &App) {
        let Some(active) = self.active_file(cx) else {
            return;
        };
        if self.recent_files.first() != Some(&active) {
            self.recent_files.retain(|path| path != &active);
            self.recent_files.insert(0, active);
            self.recent_files.truncate(RECENT_FILES);
        }
    }

    /// Tells Back where the caret is. A file walked past with Space is no place to come back to.
    fn track_place(&mut self, cx: &App) {
        let Some(tab) = self.pane().read(cx).active_tab() else {
            return;
        };
        if tab.pass_through {
            return;
        }
        let cursor = tab.editor.read(cx).cursor_position();
        let now = Place {
            path: tab.path.clone(),
            line: cursor.line,
            column: cursor.character,
        };
        self.places.moved(now);
    }

    /// Cmd+[ and Cmd+] (IntelliJ's Back and Forward): the caret goes back to where it jumped from,
    /// or ahead again, reopening a tab closed since.
    fn travel(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folders) = self.folders(cx) else {
            return;
        };
        let exists = |rel: &Path| folders.absolute(rel).is_some_and(|abs| abs.is_file());
        let place = match back {
            true => self.places.back(exists),
            false => self.places.forward(exists),
        };
        if let Some(place) = place {
            self.open_here(
                &place.path,
                Some((place.line, place.column)),
                false,
                window,
                cx,
            );
            self.focus_editor_area(window, cx);
        }
    }

    /// The tree shows the file in the active tab (IntelliJ's "always select opened file").
    fn follow_active_file(&mut self, cx: &mut Context<Self>) {
        if !crate::settings(cx).follow_active_file {
            return;
        }
        let active = self.active_file(cx);
        if active == self.followed {
            return;
        }
        self.followed = active.clone();
        if let (Some(panel), Some(path)) = (self.panel.clone(), active) {
            panel.update(cx, |panel, cx| panel.reveal(&path, cx));
        }
    }

    /// The tree's selection, relative to the open folder.
    /// The open folders in the tree, or None when the tree is hidden; for the UI checks.
    pub fn tree_expanded(&self, cx: &App) -> Option<Vec<PathBuf>> {
        let panel = self.panel.as_ref().filter(|_| self.tree_visible)?;
        Some(panel.read(cx).expanded_dirs())
    }

    /// The rows the tree shows; for the UI checks.
    pub fn tree_rows(&self, cx: &App) -> Vec<PathBuf> {
        self.panel
            .as_ref()
            .map(|panel| panel.read(cx).row_paths())
            .unwrap_or_default()
    }

    pub fn tree_selection(&self, cx: &App) -> Option<PathBuf> {
        self.panel
            .as_ref()?
            .read(cx)
            .selected()
            .map(Path::to_path_buf)
    }

    /// The active tab's text as the editor holds it (tests read it to check editing keys).
    /// The active Markdown tab's words and characters, and whether they are the selection's; for
    /// the UI checks.
    pub fn counts(&self, cx: &App) -> Option<(usize, usize, bool)> {
        self.pane().read(cx).active_counts(cx)
    }

    /// Whether the editor and the preview show, and the editor's share of the width; for the UI checks.
    pub fn editor_panes(&self, cx: &App) -> (bool, bool, f32) {
        self.pane().read(cx).panes()
    }

    pub fn active_text(&self, cx: &App) -> Option<String> {
        let tabs = self.pane().read(cx);
        Some(tabs.active_tab()?.editor.read(cx).value().to_string())
    }

    /// Shows changed settings in this window's tabs and tree.
    fn apply_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for side in self.sides() {
            side.update(cx, |tabs, cx| tabs.apply_settings(window, cx));
        }
        if let Some(panel) = &self.panel {
            panel.update(cx, |panel, cx| panel.apply_settings(cx));
        }
        cx.notify();
    }

    /// Cmd+, : the Settings dialog over the window, with the keyboard; again, it closes.
    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.close_settings(window, cx);
            return;
        }
        self.overlay = None;
        let view = cx.new(|cx| SettingsView::new(window, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, _: &CloseSettings, window, cx| {
                this.close_settings(window, cx)
            });
        let return_focus = window.focused(cx);
        view.read(cx).focus_handle(cx).focus(window, cx);
        self.settings = Some(SettingsDialog {
            view,
            return_focus,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Closes the Settings dialog and gives focus back to where it was.
    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.settings.take() else {
            return;
        };
        match dialog.return_focus {
            Some(handle) => handle.focus(window, cx),
            None => self.focus_editor_area(window, cx),
        }
        cx.notify();
    }

    /// The active tab's file, relative to the open folder.
    pub fn active_file(&self, cx: &App) -> Option<PathBuf> {
        self.pane().read(cx).active_tab().map(|t| t.path.clone())
    }

    /// Which heading's section the outline marks; for the UI checks.
    pub fn outline_section(&self, cx: &App) -> Option<usize> {
        self.pane().read(cx).outline_section(cx)
    }

    /// What the status bar says in place of a path (a file that did not open as text); for the UI
    /// checks.
    pub fn tabs_message(&self, cx: &App) -> Option<String> {
        self.pane().read(cx).error.clone()
    }

    /// The open folder search's count line ("1 match in 1 file"); for the UI checks.
    pub fn search_summary(&self, cx: &App) -> Option<String> {
        match &self.overlay.as_ref()?.view {
            OverlayView::Search(view) => view.read(cx).summary(),
            OverlayView::Finder(_) | OverlayView::History(_) => None,
        }
    }

    /// The folder search's preview: its file and the text it has selected; for the UI checks.
    pub fn search_preview(&self, cx: &App) -> Option<(String, String)> {
        match &self.overlay.as_ref()?.view {
            OverlayView::Search(view) => view.read(cx).preview(cx),
            OverlayView::Finder(_) | OverlayView::History(_) => None,
        }
    }

    /// How many earlier saves Local History lists once it has read them; `None` while it is
    /// closed. For the UI checks.
    pub fn history_stops(&self, cx: &App) -> Option<usize> {
        match &self.overlay.as_ref()?.view {
            OverlayView::History(view) => view.read(cx).stops(),
            OverlayView::Finder(_) | OverlayView::Search(_) => None,
        }
    }

    /// Whether focus mode (Cmd+Shift+F12) is on; for the UI checks.
    pub fn focus_mode(&self) -> bool {
        self.focus_mode.is_some()
    }

    /// Whether the Settings dialog is open; for the UI checks.
    pub fn settings_open(&self) -> bool {
        self.settings.is_some()
    }

    /// Whether the file finder is open; for the UI checks.
    pub fn finder_open(&self) -> bool {
        matches!(
            self.overlay,
            Some(Overlay {
                view: OverlayView::Finder(_),
                ..
            })
        )
    }

    /// Every tab's file, in tab order; for the UI checks.
    pub fn open_files(&self, cx: &App) -> Vec<PathBuf> {
        self.sides()
            .iter()
            .flat_map(|side| side.read(cx).session_tabs(cx).0)
            .map(|tab| tab.path)
            .collect()
    }

    /// Each side's files, left then right (none while the editor is not split); for the UI checks.
    pub fn split_files(&self, cx: &App) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let files = |side: &Entity<EditorTabs>| -> Vec<PathBuf> {
            let (tabs, _) = side.read(cx).session_tabs(cx);
            tabs.into_iter().map(|tab| tab.path).collect()
        };
        let right = self.split.as_ref().map(files).unwrap_or_default();
        (files(&self.tabs), right)
    }

    /// The window's first folder, if any.
    pub fn root(&self, cx: &App) -> Option<PathBuf> {
        self.folders(cx)
            .map(|folders| folders.first().to_path_buf())
    }

    /// The window's folders, if any.
    pub fn folders(&self, cx: &App) -> Option<Folders> {
        self.panel.as_ref().map(|p| p.read(cx).folders().clone())
    }

    /// The tree's width and the terminal's height at 100% zoom; for the UI checks.
    pub fn island_sizes(&self, cx: &App) -> (Option<f32>, f32) {
        let tree = self.panel.as_ref().map(|p| p.read(cx).width);
        (tree, self.terminal_height)
    }

    /// The lines the terminal in front shows, when the terminal is open; for the UI checks.
    pub fn terminal_lines(&self, cx: &App) -> Option<Vec<String>> {
        let terminal = self.terminal.as_ref().filter(|t| t.visible)?;
        Some(terminal.view.read(cx).visible_lines(cx))
    }

    /// How many terminal tabs there are; for the UI checks.
    pub fn terminal_tabs(&self, cx: &App) -> usize {
        self.terminal.as_ref().map_or(0, |t| t.view.read(cx).len())
    }

    /// Each terminal tab's title; for the UI checks.
    pub fn terminal_titles(&self, cx: &App) -> Vec<String> {
        self.terminal
            .as_ref()
            .map_or_else(Vec::new, |t| t.view.read(cx).titles())
    }

    fn terminal_focused(&self, window: &Window, cx: &App) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(|t| t.view.read(cx).contains_focused(window, cx))
    }

    /// Gives the keyboard to the terminal tab in front.
    fn focus_terminal(&self, window: &mut Window, cx: &mut App) {
        let handle = self
            .terminal
            .as_ref()
            .and_then(|t| t.view.read(cx).focus_handle(cx));
        if let Some(handle) = handle {
            handle.focus(window, cx);
        }
    }

    /// Alt+F12, as in IntelliJ: shows the terminal (starting a shell when there is none) and gives
    /// it focus; pressed in the terminal, hides it and goes back to the editor.
    fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_focused(window, cx) {
            if let Some(terminal) = &mut self.terminal {
                terminal.visible = false;
            }
            self.focus_editor_area(window, cx);
            cx.notify();
            return;
        }
        if self.show_terminal(None, window, cx).is_some() {
            self.focus_terminal(window, cx);
        }
        cx.notify();
    }

    /// Cmd+T, as in IntelliJ's terminal: a new shell in its own tab, in front and with the keyboard.
    fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let existed = self.terminal.is_some();
        let Some(view) = self.show_terminal(None, window, cx).map(|t| t.view.clone()) else {
            return;
        };
        // A terminal that was just started already has its first tab.
        if existed && !view.update(cx, |tabs, cx| tabs.add(window, cx)) {
            return;
        }
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// The tree's Open in Terminal: a new shell tab in the folder `rel`, in front with the keyboard.
    fn open_terminal_in(&mut self, rel: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.folders(cx).and_then(|folders| folders.absolute(rel)) else {
            return;
        };
        let existed = self.terminal.is_some();
        let Some(view) = self
            .show_terminal(Some(&dir), window, cx)
            .map(|t| t.view.clone())
        else {
            return;
        };
        if !existed || view.update(cx, |tabs, cx| tabs.add_in(&dir, window, cx)) {
            self.focus_terminal(window, cx);
        }
        cx.notify();
    }

    /// Shows the terminal, starting a shell in the open folder when there is none. None when no
    /// folder is open or the shell could not start.
    fn show_terminal(
        &mut self,
        initial_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&Terminal> {
        self.end_focus_mode(cx);
        if self.terminal.is_none() {
            let dir = initial_dir
                .map(Path::to_path_buf)
                .or_else(|| self.root(cx))?;
            if !self.start_terminal(&[dir], &[], 0, window, cx) {
                return None;
            }
        }
        let terminal = self.terminal.as_mut()?;
        terminal.visible = true;
        Some(terminal)
    }

    /// Starts the terminal, hidden, with a tab in each of `folders`, named as in `names`, and
    /// `active` in front. False when no folder is open or no shell could start.
    fn start_terminal(
        &mut self,
        folders: &[PathBuf],
        names: &[String],
        active: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(root) = self.root(cx) else {
            return false;
        };
        let view = cx.new(|_| TerminalTabs::new(root));
        if !view.update(cx, |tabs, cx| {
            tabs.restore(folders, names, active, window, cx)
        }) {
            return false;
        }
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &TerminalTabsEvent, window, cx| match event {
                TerminalTabsEvent::Empty { had_focus } => {
                    this.terminal = None;
                    if *had_focus {
                        this.focus_editor_area(window, cx);
                    }
                    cx.notify();
                }
                // As IntelliJ does on going to its terminal: what runs there sees the edits.
                TerminalTabsEvent::Focused => {
                    if crate::settings(cx).auto_save {
                        this.save_edited(window, cx);
                    }
                }
            },
        );
        self.terminal = Some(Terminal {
            view,
            visible: false,
            _subscription: subscription,
        });
        true
    }

    fn tree_focused(&self, window: &Window, cx: &App) -> bool {
        self.panel
            .as_ref()
            .is_some_and(|p| p.read(cx).focus_handle(cx).contains_focused(window, cx))
    }

    /// Cmd+O. A window with folders asks, as IntelliJ does, whether the folder joins it or opens
    /// in a new window; nothing open is replaced either way.
    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        let from = self.window;
        let has_folders = self.panel.is_some();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(root) = paths.into_iter().next() else {
                return;
            };
            let Ok(root) = std::fs::canonicalize(root) else {
                return;
            };
            if has_folders {
                let Ok(answer) = this.update_in(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Info,
                        "Open the folder in this window or in a new one?",
                        None,
                        &["This Window", "New Window", "Cancel"],
                        cx,
                    )
                }) else {
                    return;
                };
                match answer.await {
                    Ok(0) => {
                        let _ = this
                            .update_in(cx, |this, window, cx| this.add_folder(root, window, cx));
                        return;
                    }
                    Ok(1) => {}
                    _ => return,
                }
            }
            let _ = cx.update(|_, cx| open_folder_from(root, from, cx).detach());
        })
        .detach();
    }

    fn focus_tree(&mut self, _: &FocusTree, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.panel.clone() else {
            return;
        };
        if self.tree_focused(window, cx) {
            self.show_tree(false, cx);
            self.focus_editor_area(window, cx);
        } else {
            self.show_tree(true, cx);
            panel.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// The tab bar offers a hidden tree back, so it is told too.
    fn show_tree(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            self.end_focus_mode(cx);
        }
        self.tree_visible = visible;
        self.tabs.update(cx, |tabs, cx| {
            tabs.tree_hidden = !visible;
            cx.notify();
        });
    }

    /// Cmd+Shift+F12 (IntelliJ's Hide All Tool Windows): focus mode hides the tree, the terminal
    /// and the tab bars, leaving the text; pressed again, it shows what it hid.
    fn toggle_focus_mode(
        &mut self,
        _: &ToggleFocusMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel.is_none() {
            return;
        }
        if let Some(hid) = self.focus_mode.take() {
            self.set_tab_bars(true, cx);
            if hid.tree {
                self.show_tree(true, cx);
            }
            if let Some(terminal) = self.terminal.as_mut().filter(|_| hid.terminal) {
                terminal.visible = true;
            }
        } else {
            let panel_focused = self.tree_focused(window, cx) || self.terminal_focused(window, cx);
            self.focus_mode = Some(FocusMode {
                tree: self.tree_visible,
                terminal: self.terminal.as_ref().is_some_and(|t| t.visible),
            });
            self.show_tree(false, cx);
            if let Some(terminal) = &mut self.terminal {
                terminal.visible = false;
            }
            self.set_tab_bars(false, cx);
            if panel_focused {
                self.focus_editor_area(window, cx);
            }
        }
        cx.notify();
    }

    /// Showing the tree or the terminal on its own ends focus mode: the tab bars come back.
    fn end_focus_mode(&mut self, cx: &mut Context<Self>) {
        if self.focus_mode.take().is_some() {
            self.set_tab_bars(true, cx);
        }
    }

    fn set_tab_bars(&self, shown: bool, cx: &mut Context<Self>) {
        for side in self.sides() {
            side.update(cx, |tabs, cx| {
                tabs.focus_mode = !shown;
                cx.notify();
            });
        }
    }

    /// Opens the finder over the window, or closes it and gives focus back.
    fn toggle_finder(&mut self, _: &ToggleFinder, window: &mut Window, cx: &mut Context<Self>) {
        if self.finder_open() {
            self.close_overlay(true, window, cx);
            return;
        }
        let Some(folders) = self.folders(cx) else {
            return;
        };
        let cached = self.file_index.clone();
        let view = cx.new(|cx| Finder::new(folders.clone(), cached, window, cx));
        self.refresh_file_index(folders, cx);
        self.show_finder(view, window, cx);
    }

    /// Cmd+E (IntelliJ's Recent Files): the finder over the files that were active, latest first,
    /// then the other open tabs; or closes it.
    fn open_recent_files(&mut self, _: &RecentFiles, window: &mut Window, cx: &mut Context<Self>) {
        if self.finder_open() {
            self.close_overlay(true, window, cx);
            return;
        }
        let Some(folders) = self.folders(cx) else {
            return;
        };
        let mut recent = self.recent_files.clone();
        for open in self.open_files(cx) {
            if !recent.contains(&open) {
                recent.push(open);
            }
        }
        let recent = recent.iter().map(|path| paths::relative(path)).collect();
        let view = cx.new(|cx| Finder::recent(folders, recent, window, cx));
        self.show_finder(view, window, cx);
    }

    /// Alt+Shift+H (IntelliJ's Local History): the active file's earlier saves over the window,
    /// beside the file now; or closes them.
    fn show_local_history(
        &mut self,
        _: &ShowLocalHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.overlay,
            Some(Overlay {
                view: OverlayView::History(_),
                ..
            })
        ) {
            self.close_overlay(true, window, cx);
            return;
        }
        let Some(folders) = self.folders(cx) else {
            return;
        };
        let Some(tab) = self.pane().read(cx).active_tab() else {
            return;
        };
        let Some(file) = folders.absolute(&tab.path) else {
            return;
        };
        let name = tab
            .path
            .file_name()
            .map(paths::display_name)
            .unwrap_or_default();
        let now = tab.editor.read(cx).text().to_string();
        let view = cx.new(|cx| LocalHistory::new(file, name, now, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &HistoryEvent, window, cx| match event {
                HistoryEvent::Restore(text) => {
                    this.close_overlay(true, window, cx);
                    this.pane()
                        .clone()
                        .update(cx, |tabs, cx| tabs.restore_text(text, window, cx));
                }
                HistoryEvent::Dismiss => this.close_overlay(true, window, cx),
            },
        );
        let focus = view.read(cx).focus_handle(cx);
        self.show_overlay(OverlayView::History(view), focus, subscription, window, cx);
    }

    /// Shows `view` over the window and acts on what is picked in it.
    fn show_finder(&mut self, view: Entity<Finder>, window: &mut Window, cx: &mut Context<Self>) {
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &FinderEvent, window, cx| match event {
                FinderEvent::Open(path) => {
                    this.close_overlay(false, window, cx);
                    this.open_here(path, None, false, window, cx);
                    this.focus_editor_area(window, cx);
                }
                FinderEvent::GoToLine { line, column } => {
                    let (line, column) = (*line, *column);
                    this.close_overlay(true, window, cx);
                    this.places.jumping();
                    this.pane()
                        .clone()
                        .update(cx, |tabs, cx| tabs.go_to_line(line, column, window, cx));
                }
                FinderEvent::Dismiss => this.close_overlay(true, window, cx),
                FinderEvent::FocusLost => this.close_overlay(false, window, cx),
            },
        );
        let focus = view.read(cx).focus_handle(cx);
        self.show_overlay(OverlayView::Finder(view), focus, subscription, window, cx);
    }

    /// Cmd+L (IntelliJ's Go to Line): the finder, started with a colon to ask for a line of the
    /// active tab. The key works in the editor, which an open overlay would have taken the keyboard
    /// from, so this opens the finder.
    fn go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_finder(&ToggleFinder, window, cx);
        if let Some(Overlay {
            view: OverlayView::Finder(finder),
            ..
        }) = &self.overlay
        {
            finder.update(cx, |finder, cx| finder.set_query(":", window, cx));
        }
    }

    /// Opens the folder search over the window, or closes it and gives focus back.
    fn toggle_search(&mut self, _: &ToggleSearch, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.overlay,
            Some(Overlay {
                view: OverlayView::Search(_),
                ..
            })
        ) {
            self.close_overlay(true, window, cx);
            return;
        }
        let Some(folders) = self.folders(cx) else {
            return;
        };
        // From the tree, a selected folder is what is searched.
        let scope = self
            .tree_focused(window, cx)
            .then(|| self.panel.as_ref()?.read(cx).selected_folder())
            .flatten();
        self.open_search(folders, scope, None, window, cx);
    }

    /// Alt+F7 (IntelliJ's Find Usages, on a file): the Markdown lines that link to the active
    /// file, in the folder search's list.
    fn find_backlinks(&mut self, _: &FindBacklinks, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(folders), Some(file)) = (self.folders(cx), self.active_file(cx)) else {
            return;
        };
        let Some(target) = folders.absolute(&file) else {
            return;
        };
        self.open_search(folders, None, Some(target), window, cx);
    }

    fn open_search(
        &mut self,
        folders: Folders,
        scope: Option<PathBuf>,
        links_to: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| SearchPanel::new(folders, scope, links_to, window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SearchEvent, window, cx| match event {
                SearchEvent::Open { path, line } => {
                    this.close_overlay(false, window, cx);
                    let line = *line;
                    this.places.jumping();
                    this.open_here(path, Some((line, 0)), false, window, cx);
                    this.focus_editor_area(window, cx);
                }
                SearchEvent::Dismiss => this.close_overlay(true, window, cx),
                SearchEvent::FocusLost => this.close_overlay(false, window, cx),
            },
        );
        let focus = view.read(cx).focus_handle(cx);
        self.show_overlay(OverlayView::Search(view), focus, subscription, window, cx);
    }

    fn show_overlay(
        &mut self,
        view: OverlayView,
        focus: FocusHandle,
        subscription: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Switching straight from one overlay to the other keeps the original place to return to.
        let return_focus = match self.overlay.take() {
            Some(previous) => previous.return_focus,
            None => window.focused(cx),
        };
        focus.focus(window, cx);
        self.overlay = Some(Overlay {
            view,
            return_focus,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// `restore_focus` gives focus back to where it was before the overlay opened.
    fn close_overlay(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overlay) = self.overlay.take() else {
            return;
        };
        if restore_focus {
            match overlay.return_focus {
                Some(handle) => handle.focus(window, cx),
                None => self.focus_editor_area(window, cx),
            }
        }
        cx.notify();
    }

    /// The editor: one island, or two side by side while split, the gap between resizing them.
    fn render_editors(&self, cx: &mut Context<Self>) -> Div {
        let Some(right) = self.split.clone() else {
            return self.editor_island(self.tabs.clone(), false, cx).flex_1();
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<PaneResize>, _, cx| {
                    let bounds = event.bounds;
                    let share = (event.event.position.x - bounds.left()) / bounds.size.width;
                    this.split_ratio = share.clamp(0.2, 0.8);
                    cx.notify();
                }),
            )
            .child(
                self.editor_island(self.tabs.clone(), false, cx)
                    .flex_none()
                    .w(relative(self.split_ratio)),
            )
            .child(
                div()
                    .id("pane-resize")
                    .flex_none()
                    .w(z(size::ISLAND_GAP, cx))
                    .h_full()
                    .cursor_col_resize()
                    .on_drag(PaneResize, |_, _, _, cx| cx.new(|_| EmptyView)),
            )
            .child(self.editor_island(right, true, cx).flex_1())
    }

    /// One side of the editor on its island; files dropped on it open there. A single editor
    /// keeps the place over its right half where a dropped file splits it.
    fn editor_island(&self, side: Entity<EditorTabs>, right: bool, cx: &mut Context<Self>) -> Div {
        island(cx)
            .min_w_0()
            .flex()
            .on_drop(cx.listener(move |this, items: &DraggedItems, window, cx| {
                this.drop_into(right, &items.paths, window, cx)
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.drop_from_finder(right, paths.paths(), window, cx)
            }))
            .child(side)
            .when(self.split.is_none(), |el| el.child(self.split_zone(cx)))
            .child(island_corners(cx))
    }

    /// Over a single editor's right half: a file dropped here opens beside the others, splitting
    /// the editor. It shows, tinted with an edge, only while something is dragged over it.
    fn split_zone(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = theme::colors(cx);
        let (tint, edge, width) = (c(p.accent).opacity(0.12), c(p.accent), z(2., cx));
        div()
            .id("split-zone")
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(relative(0.5))
            .drag_over::<DraggedItems>(move |style, _, _, _| {
                style.bg(tint).border_l(width).border_color(edge)
            })
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.bg(tint).border_l(width).border_color(edge)
            })
            .on_drop(cx.listener(|this, items: &DraggedItems, window, cx| {
                this.drop_into(true, &items.paths, window, cx)
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_into(true, paths.paths(), window, cx)
            }))
    }

    fn focus_editor(&mut self, _: &FocusEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_editor_area(window, cx);
    }

    fn focus_editor_area(&self, window: &mut Window, cx: &mut App) {
        let handle = self.pane().read(cx).focus_handle(cx);
        handle.focus(window, cx);
    }

    /// What the copy actions copy: the tree's selection, top to bottom, when the tree has focus;
    /// else the active file and its selected lines.
    fn copy_source(&self, window: &Window, cx: &App) -> Option<CopySource> {
        if self.tree_focused(window, cx) {
            let selection = self.panel.as_ref()?.read(cx).selection();
            return (!selection.is_empty()).then_some((selection, None));
        }
        let tabs = self.pane().read(cx);
        let tab = tabs.active_tab()?;
        Some((vec![tab.path.clone()], tabs.active_lines(cx)))
    }

    fn copy(&mut self, text: String, label: &'static str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.show_copied(text, label, cx);
    }

    /// The stem shows what went on the clipboard, then fades back.
    fn show_copied(&mut self, text: String, label: &'static str, cx: &mut Context<Self>) {
        self.copy_seq += 1;
        self.copied = Some(Copied {
            text,
            label,
            at: Instant::now(),
            seq: self.copy_seq,
        });
        // Redraw when the hold ends (the fade starts) and when the fade ends.
        for wait in [COPIED_FOR, COPIED_FOR + FADE] {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        cx.notify();
    }

    fn copy_path(&mut self, _: &CopyPath, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(folders), Some((rels, _))) = (self.folders(cx), self.copy_source(window, cx))
        else {
            return;
        };
        // The window's node of several folders is on no disk: nothing to copy.
        let paths: Vec<String> = rels
            .iter()
            .filter_map(|rel| folders.mount(rel))
            .map(|(root, rest, _)| paths::absolute(root, &rest))
            .collect();
        let label = if paths.len() > 1 {
            "Copied paths"
        } else {
            "Copied path"
        };
        if !paths.is_empty() {
            self.copy(paths.join("\n"), label, cx);
        }
    }

    fn copy_relative_path(
        &mut self,
        _: &CopyRelativePath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(folders), Some((rels, lines))) = (self.folders(cx), self.copy_source(window, cx))
        else {
            return;
        };
        // Inside its own folder, as IntelliJ's Copy Path From Content Root.
        let inside: Vec<PathBuf> = rels.iter().map(|rel| folders.inside(rel)).collect();
        match (inside.as_slice(), lines) {
            ([rel], Some((start, end))) => {
                let label = if start == end {
                    "Copied relative path and line"
                } else {
                    "Copied relative path and lines"
                };
                self.copy(paths::with_lines(rel, start, end), label, cx);
            }
            ([rel], None) => self.copy(paths::relative(rel), "Copied relative path", cx),
            (many, _) => {
                let text: Vec<String> = many.iter().map(|rel| paths::relative(rel)).collect();
                self.copy(text.join("\n"), "Copied relative paths", cx);
            }
        }
    }

    /// IntelliJ's Copy File Name: the name alone. On disk, so a folder's own row gives its name.
    fn copy_file_name(&mut self, _: &CopyFileName, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(folders), Some((rels, _))) = (self.folders(cx), self.copy_source(window, cx))
        else {
            return;
        };
        let names: Vec<String> = rels
            .iter()
            .filter_map(|rel| folders.absolute(rel))
            .filter_map(|path| path.file_name().map(paths::display_name))
            .collect();
        let label = if names.len() > 1 {
            "Copied file names"
        } else {
            "Copied file name"
        };
        if !names.is_empty() {
            self.copy(names.join("\n"), label, cx);
        }
    }

    /// Shows the tree selection, or the active file, in a Finder window.
    fn reveal_in_finder(
        &mut self,
        _: &RevealInFinder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(folders), Some((rels, _))) = (self.folders(cx), self.copy_source(window, cx))
        else {
            return;
        };
        let paths: Vec<PathBuf> = rels
            .iter()
            .filter_map(|rel| folders.absolute(rel))
            .collect();
        if paths.is_empty() {
            return;
        }
        if let Err(err) = std::process::Command::new("open")
            .arg("-R")
            .args(paths)
            .spawn()
        {
            eprintln!("subwy: could not reveal in Finder: {err}");
        }
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        self.pane()
            .clone()
            .update(cx, |tabs, cx| tabs.save_active(window, cx));
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.pane()
            .clone()
            .update(cx, |tabs, cx| tabs.close_active(window, cx));
    }

    fn reopen_closed_tab(
        &mut self,
        _: &ReopenClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane()
            .clone()
            .update(cx, |tabs, cx| tabs.reopen_closed(window, cx));
    }

    fn zoom_by(&mut self, step: i32, cx: &mut Context<Self>) {
        let current = cx.try_global::<theme::Zoom>().map_or(100, |z| z.0);
        let index = ZOOM_STEPS.iter().position(|&s| s == current).unwrap_or(2) as i32;
        let next = if step == 0 {
            100
        } else {
            ZOOM_STEPS[(index + step).clamp(0, ZOOM_STEPS.len() as i32 - 1) as usize]
        };
        theme::set_zoom(next, cx);
        self.schedule_save(cx);
        cx.notify();
    }
}

/// A rounded sheet of paper on the desk: the tree, the editor and the terminal are each one.
/// Its last child must be [`island_corners`].
fn island(cx: &App) -> Div {
    let p = theme::colors(cx);
    div()
        .relative()
        .rounded(z(size::ISLAND_RADIUS, cx))
        .overflow_hidden()
        .bg(c(p.paper))
}

/// Paints the desk over an island's corners, outside the rounding. GPUI clips what an island holds
/// to a rectangle, so a selected row, the editor or the terminal would otherwise square the corners.
pub(crate) fn island_corners(cx: &App) -> impl IntoElement {
    let desk = c(theme::colors(cx).desk);
    let radius = z(size::ISLAND_RADIUS, cx);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // A quarter circle as one cubic curve: its control points sit this far from the corner.
            let pull = radius * (1. - 0.5523);
            let (left, right, top, bottom) =
                (bounds.left(), bounds.right(), bounds.top(), bounds.bottom());
            for (x, y, dx, dy) in [
                (left, top, 1., 1.),
                (right, top, -1., 1.),
                (left, bottom, 1., -1.),
                (right, bottom, -1., -1.),
            ] {
                let mut corner = PathBuilder::fill();
                corner.move_to(point(x, y));
                corner.line_to(point(x + radius * dx, y));
                corner.cubic_bezier_to(
                    point(x, y + radius * dy),
                    point(x + pull * dx, y),
                    point(x, y + pull * dy),
                );
                corner.close();
                if let Ok(path) = corner.build() {
                    window.paint_path(path, desk);
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::colors(cx);
        let tabs = self.pane().read(cx);
        let active = tabs.active_tab();
        let folders = self.folders(cx);
        let folder = folders.as_ref().map(|f| f.name().to_string());
        // What the copy keys copy: a path inside its own folder.
        let inside = |rel: &Path| match &folders {
            Some(folders) => folders.inside(rel),
            None => rel.to_path_buf(),
        };
        let file = active.map(|t| paths::relative(&t.path));
        let stem = if self.tree_focused(window, cx) {
            self.panel
                .as_ref()
                .and_then(|p| p.read(cx).selected().map(|s| paths::relative(&inside(s))))
        } else {
            active.map(|t| match tabs.active_lines(cx) {
                Some((start, end)) => paths::with_lines(&inside(&t.path), start, end),
                None => paths::relative(&inside(&t.path)),
            })
        };
        let stem = match self.panel {
            // A settings file that could not be used says so until a file is open.
            Some(_) => tabs
                .error
                .clone()
                .or_else(|| {
                    active
                        .is_none()
                        .then(|| cx.global::<crate::UserSettings>().error.clone())
                        .flatten()
                })
                .or(stem),
            None => Some("No folder open".to_string()),
        };
        let language = active.map(|t| status_bar::language_label(&t.language));
        let line_ending = active.map(|t| match t.line_ending {
            subwy_project::fs::LineEnding::Lf => "LF",
            subwy_project::fs::LineEnding::Crlf => "CRLF",
        });
        let counts = tabs
            .active_counts(cx)
            .map(|(words, chars, selected)| status_bar::counts_label(words, chars, selected));
        let zoom = cx.try_global::<theme::Zoom>().map_or(100, |z| z.0);
        let copied = self.copied.clone();

        div()
            .key_context(if self.panel.is_some() {
                WORKSPACE
            } else {
                "Workspace empty"
            })
            .track_focus(&self.focus_handle)
            .on_drag_move(cx.listener(Self::finder_drag_move))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(|_, _: &NewWindow, _, cx| {
                cx.defer(|cx| {
                    open_empty_window(cx).detach();
                })
            }))
            .on_action(cx.listener(Self::focus_tree))
            .on_action(cx.listener(Self::focus_editor))
            .on_action(cx.listener(Self::toggle_finder))
            .on_action(cx.listener(Self::open_recent_files))
            .on_action(cx.listener(Self::show_local_history))
            .on_action(cx.listener(|this, _: &Back, window, cx| this.travel(true, window, cx)))
            .on_action(cx.listener(|this, _: &Forward, window, cx| this.travel(false, window, cx)))
            // IntelliJ's double Shift (Search Everywhere) finds files, as Cmd+Shift+O does.
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                    let keys = event.modifiers;
                    let others = keys.control || keys.alt || keys.platform || keys.function;
                    if this
                        .double_shift
                        .modifiers(keys.shift, others, Instant::now())
                    {
                        this.toggle_finder(&ToggleFinder, window, cx);
                    }
                }),
            )
            .capture_key_down(
                cx.listener(|this, _: &KeyDownEvent, _, _| this.double_shift.other_input()),
            )
            .capture_any_mouse_down(
                cx.listener(|this, _: &MouseDownEvent, _, _| this.double_shift.other_input()),
            )
            .on_action(cx.listener(Self::go_to_line))
            .on_action(cx.listener(Self::toggle_search))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::toggle_focus_mode))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(Self::copy_path))
            .on_action(cx.listener(Self::copy_relative_path))
            .on_action(cx.listener(Self::copy_file_name))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::reveal_in_finder))
            .when(self.panel.is_none(), |el| {
                el.on_action(
                    cx.listener(|this, _: &SelectPrev, _, cx| this.move_recent(Way::Up, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &SelectNext, _, cx| this.move_recent(Way::Down, cx)),
                )
                .on_action(cx.listener(|this, _: &Collapse, _, cx| this.move_recent(Way::Left, cx)))
                .on_action(cx.listener(|this, _: &Expand, _, cx| this.move_recent(Way::Right, cx)))
                .on_action(
                    cx.listener(|this, _: &Open, _, cx| this.open_recent(this.recent_selected, cx)),
                )
            })
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::reopen_closed_tab))
            .on_action(cx.listener(Self::find_backlinks))
            .on_action(cx.listener(|this, _: &Quit, window, cx| {
                // Without unsaved changes the app-wide handler quits.
                if !this.confirm_discard(AfterDiscard::Quit, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                this.pane()
                    .clone()
                    .update(cx, |tabs, cx| tabs.activate_offset(-1, window, cx))
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.pane()
                    .clone()
                    .update(cx, |tabs, cx| tabs.activate_offset(1, window, cx))
            }))
            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
                this.pane()
                    .clone()
                    .update(cx, |tabs, cx| tabs.toggle_preview(cx));
                this.schedule_save(cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_by(1, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_by(-1, cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom_by(0, cx)))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(p.desk))
            .text_color(c(p.ink))
            .child(title_bar::render(folder.as_deref(), file.as_deref(), cx))
            .child(
                // The islands on the desk (IntelliJ's layout): the tree and the editor side by side,
                // the terminal across the bottom. The gaps between them resize them.
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .px(z(size::ISLAND_GAP, cx))
                    .pb(z(size::ISLAND_GAP, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .when_some(
                                self.panel.clone().filter(|_| self.tree_visible),
                                |el, panel| {
                                    el.child(panel).child(
                                        div()
                                            .id("tree-resize")
                                            .flex_none()
                                            .w(z(size::ISLAND_GAP, cx))
                                            .h_full()
                                            .cursor_col_resize()
                                            .on_drag(ResizeDrag, |_, _, _, cx| {
                                                cx.new(|_| EmptyView)
                                            }),
                                    )
                                },
                            )
                            .child(match self.panel {
                                Some(_) => self.render_editors(cx).into_any_element(),
                                None => {
                                    let this = cx.entity().downgrade();
                                    island(cx)
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .child(empty_state::render(
                                            &self.recent_shown(cx),
                                            self.recent_selected,
                                            move |index, _, cx| {
                                                let _ = this.update(cx, |this, cx| {
                                                    this.open_recent(index, cx)
                                                });
                                            },
                                            window,
                                            cx,
                                        ))
                                        .child(island_corners(cx))
                                        .into_any_element()
                                }
                            }),
                    )
                    .when_some(
                        self.terminal.as_ref().filter(|t| t.visible),
                        |el, terminal| {
                            el.child(
                                div()
                                    .id("terminal-resize")
                                    .flex_none()
                                    .h(z(size::ISLAND_GAP, cx))
                                    .w_full()
                                    .cursor_row_resize()
                                    .on_drag(TerminalResize, |_, _, _, cx| cx.new(|_| EmptyView)),
                            )
                            .child(
                                island(cx)
                                    .flex_none()
                                    .h(z(self.terminal_height, cx))
                                    .on_drag_move(cx.listener(
                                        |this,
                                         event: &DragMoveEvent<TerminalResize>,
                                         window,
                                         cx| {
                                            let zoom = theme::zoom(cx);
                                            // The pointer holds the middle of the gap above.
                                            let height = (event.bounds.bottom()
                                                - event.event.position.y)
                                                .as_f32()
                                                / zoom
                                                - size::ISLAND_GAP / 2.;
                                            // Leave the editor room; the window may be short.
                                            let most = (window.viewport_size().height.as_f32()
                                                / zoom
                                                - 200.)
                                                .max(size::TERMINAL_MIN);
                                            this.terminal_height =
                                                height.clamp(size::TERMINAL_MIN, most);
                                            cx.notify();
                                        },
                                    ))
                                    .on_drop(cx.listener(
                                        |this, items: &DraggedItems, window, cx| {
                                            this.drop_on_terminal(&items.paths, window, cx)
                                        },
                                    ))
                                    .on_drop(cx.listener(
                                        |this, paths: &ExternalPaths, window, cx| {
                                            this.drop_on_terminal(paths.paths(), window, cx)
                                        },
                                    ))
                                    .child(terminal.view.clone())
                                    .child(island_corners(cx)),
                            )
                        },
                    ),
            )
            .child(status_bar::render(
                Status {
                    stem: stem.as_deref(),
                    copied: copied.as_ref(),
                    counts,
                    language: language.as_deref(),
                    line_ending,
                    zoom,
                },
                cx,
            ))
            .when_some(self.overlay.as_ref(), |el, overlay| {
                // A click beside it closes it, as Escape does.
                let close = cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_overlay(true, window, cx)
                });
                match &overlay.view {
                    OverlayView::Finder(view) => el.child(finder::overlay(view.clone(), close, cx)),
                    OverlayView::Search(view) => {
                        el.child(search_panel::overlay(view.clone(), close, cx))
                    }
                    OverlayView::History(view) => {
                        el.child(local_history::overlay(view.clone(), close, cx))
                    }
                }
            })
            .when_some(self.settings.as_ref(), |el, dialog| {
                // A click beside the dialog closes it.
                let close = cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_settings(window, cx)
                });
                el.child(settings_view::dialog(
                    dialog.view.clone(),
                    close,
                    window,
                    cx,
                ))
            })
    }
}
