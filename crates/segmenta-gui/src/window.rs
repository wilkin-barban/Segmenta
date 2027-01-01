//! Main window: header bar, filter sidebar, download list and detail page.
//!
//! The window owns no socket: every daemon call goes through [`Client`] on a
//! worker thread and the results are applied by a `glib` timeout tick, so the
//! GTK main loop never blocks.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use adw::prelude::*;

use crate::client::{Client, ClientError, ClientEvent, RequestBus};
use segmenta_i18n::{tr, Msg};

use crate::model::{
    BatchDeleteReport, CleanCompletedReport, DeleteSelectionSummary, DownloadItem, DownloadStatus,
    Filter, ProgressUpdate, SegmentItem, SeqStatus, Settings,
};
use crate::segment_view::SegmentaSegmentView;
use crate::{add_dialog, adw, gtk, prefs};

/// Application identifier of the desktop entry.
pub const APP_ID: &str = "io.github.wilkin.Segmenta";

/// Pure lifecycle policy (S6):
///
/// When the tray started successfully, closing the window hides it and keeps
/// the process alive (together with `app.hold()`), so background transfers continue
/// and the user can restore the window from the tray.
/// "Salir de la aplicación" from the tray is the only action that quits.
///
/// When the tray is not active (e.g. no StatusNotifierWatcher running or tray failed to spawn),
/// closing the window terminates the process as usual.
pub fn close_should_quit(tray_active: bool) -> bool {
    !tray_active
}

/// Interval of the UI tick that drains daemon events (OpenSpec 04).
const TICK: Duration = Duration::from_millis(600);

/// Locale used by every visible string (S21).
fn locale() -> segmenta_i18n::Locale {
    segmenta_i18n::current()
}

/// `download.list` page size. The list is filtered client side so the sidebar
/// counters always describe the same snapshot.
const LIST_LIMIT: u64 = 500;

/// Page size of the counting sweep that learns the real table size when the
/// snapshot comes back full. It is the largest `limit` the daemon accepts
/// (OpenSpec 07 §3.3).
const COUNT_PAGE: u64 = 1000;

/// Bound of the counting sweep: 20 pages cover 20 000 tasks. Past it the notice
/// says the total is a lower bound instead of pretending to know it.
const COUNT_PAGES_MAX: usize = 20;

/// What the content area is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewState {
    /// Waiting for the first answer.
    Loading,
    /// The daemon answered and there is nothing to list.
    Empty,
    /// The daemon could not be reached, or answered with an error.
    Error(String),
    /// At least one row is listed.
    Ready,
}

/// Handle of the main window; cheap to clone.
#[derive(Clone)]
pub struct SegmentaWindow(Rc<Inner>);

struct Inner {
    app: adw::Application,
    client: Arc<dyn Client>,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    nav: adw::NavigationView,
    stack: gtk::Stack,
    list_view: gtk::ListView,
    list_store: gtk::gio::ListStore,
    selection: gtk::SingleSelection,
    filter_list: gtk::ListBox,
    queue_list: gtk::ListBox,
    /// Packages shown in the sidebar, in daemon order.
    packages_list: gtk::ListBox,
    packages: std::cell::RefCell<Vec<crate::model::PackageRow>>,
    queue_group: gtk::Box,
    count_labels: RefCell<Vec<(Filter, gtk::Label)>>,
    empty_page: adw::StatusPage,
    error_page: adw::StatusPage,
    search_bar: gtk::SearchBar,
    /// The magnifier in the header; kept so the click path and the tests share one entry.
    search_toggle: gtk::ToggleButton,
    /// How many times the caret was moved to the entry; a headless display cannot grant
    /// focus, so the UI test observes the request instead of the grant.
    focus_attempts: std::rc::Rc<std::cell::Cell<u32>>,
    /// VPN pill in the header; hidden while no interface is configured.
    vpn_badge: gtk::Button,
    /// Last `vpn.status` answer: the text and the level the pill paints.
    vpn_state: std::cell::RefCell<Option<(String, String)>>,
    /// Set when the preferences are opened from anywhere in the window.
    preferences_requested: std::cell::Cell<bool>,
    /// Pairing dialog, when open.
    remote_dialog: std::cell::RefCell<Option<Rc<crate::remote_dialog::RemoteDialog>>>,
    /// RSS subscriptions panel, when open.
    rss_panel: std::cell::RefCell<Option<Rc<crate::rss_panel::RssPanel>>>,
    /// Local statistics panel, when open.
    stats_panel: std::cell::RefCell<Option<Rc<crate::stats_panel::StatsPanel>>>,
    store: RefCell<crate::model::DownloadStore>,
    filter: Cell<Filter>,
    query: RefCell<String>,
    queue: RefCell<Option<String>>,
    /// Package filter (Fase 3): id of the package whose downloads are shown.
    package: RefCell<Option<String>>,
    /// Guards the package sidebar rebuild, like `rebuilding_queues`.
    rebuilding_packages: Cell<bool>,
    /// The new/rename package name prompt, while it is open.
    package_dialog: RefCell<Option<adw::Dialog>>,
    /// Queue names reported by `queue.list`; never derived from the downloads.
    queues: RefCell<Vec<String>>,
    /// Real size of the download table while the snapshot is capped.
    snapshot_total: Cell<Option<usize>>,
    /// Whether `snapshot_total` is exact or only a lower bound.
    snapshot_total_exact: Cell<bool>,
    /// Short notice painted above the list when the snapshot is capped.
    truncation_label: gtk::Label,
    /// Guards the queue sidebar rebuild so a programmatic selection cannot feed
    /// back into `row_selected`.
    rebuilding_queues: Cell<bool>,
    view_state: RefCell<ViewState>,
    loading_page: gtk::Box,
    add_dialog: RefCell<Option<adw::Dialog>>,
    confirm_dialog: RefCell<Option<adw::AlertDialog>>,
    /// The batch confirmation dialog: clean completed or delete the selection.
    ///
    /// It stays open while the request is in flight, so the user never sees the
    /// destructive action close before its result is known.
    batch_dialog: RefCell<Option<BatchDialog>>,
    extract_password_dialog: RefCell<Option<ExtractPasswordDialog>>,
    /// Ids checked in multi-selection mode, kept by task id so a refresh that keeps
    /// the same tasks keeps the selection.
    selected: RefCell<BTreeSet<String>>,
    /// Explicit multi-selection mode (checkbox column), toggled from the menu.
    multi_select: Cell<bool>,
    clean_action: gtk::gio::SimpleAction,
    delete_selection_action: gtk::gio::SimpleAction,
    multi_select_action: gtk::gio::SimpleAction,
    last_clean_report: RefCell<Option<CleanCompletedReport>>,
    last_delete_report: RefCell<Option<BatchDeleteReport>>,
    last_error: RefCell<Option<String>>,
    settings: RefCell<Settings>,
    bus: RequestBus,
    pending: RefCell<Vec<(u64, Pending)>>,
    detail: RefCell<Option<DetailPage>>,
    /// A click is in flight: it focused the list and is selecting a row.
    click_intent: std::cell::Cell<bool>,
    connected: Cell<bool>,
    closed: Cell<bool>,
    tray_active: Cell<bool>,
    daemon_version: RefCell<Option<String>>,
    /// Self-update banner over the content (0.8.1).
    update_banner: adw::Banner,
    /// Last `update.status` answer, for the banner and the what's-new dialog.
    update_status: RefCell<Option<Value>>,
    /// Version whose post-update extension toast this process already showed.
    update_toasted: RefCell<Option<String>>,
    /// The what's-new dialog, while open.
    update_dialog: RefCell<Option<adw::Dialog>>,
}

/// Requests in flight, matched by [`RequestBus`] id.
#[derive(Debug, Clone)]
enum Pending {
    Hello,
    Reload,
    Settings,
    /// `download.status` for one task. The mark is the store's freshness at request
    /// time: an answer older than a `task_progress` already applied must not move the
    /// bar back to bytes the events went past.
    Status {
        task_id: String,
        mark: u64,
    },
    Pause(String),
    Resume(String),
    Cancel(String),
    Delete(String),
    /// `download.keep`: the partial file becomes the final file.
    Keep(String),
    /// `download.extract_password` from the detail page dialog.
    ExtractPassword(String),
    /// `download.refresh` from the detail page (Fase 5, item 2).
    Refresh(String),
    /// `package.assign` from the detail page.
    Assign(String),
    /// `download.clean_completed`: only `completed` rows, never a file.
    CleanCompleted,
    /// `download.delete_many`: one result per task of the batch.
    DeleteMany,
    /// `queue.list`: the only source of queue names.
    Queues,
    /// Next page of the counting sweep: rows already known, pages served.
    Total {
        offset: usize,
        pages: usize,
    },
    /// `update.status` for the banner (0.8.1).
    UpdateStatus,
    /// `update.apply` / `update.postpone` / `update.check_now` from the banner
    /// or its dialog: the answer is a fresh status, painted like one.
    UpdateAction,
}

/// What the batch confirmation dialog is confirming.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BatchKind {
    /// `download.clean_completed`: no checkbox, never touches a file.
    CleanCompleted { count: usize },
    /// `download.delete_many` over the checked tasks.
    DeleteSelection {
        task_ids: Vec<String>,
        summary: DeleteSelectionSummary,
    },
}

/// Widgets of the batch confirmation dialog.
/// The extraction-password dialog of one task (Fase 5, item 7): a hidden
/// password field like the site-login one, and the daemon's error shown in
/// place so the user can retry without losing the dialog.
struct ExtractPasswordDialog {
    dialog: adw::Dialog,
    entry: gtk::PasswordEntry,
    error: gtk::Label,
    accept: gtk::Button,
    cancel: gtk::Button,
    task_id: String,
    waiting: Cell<bool>,
}

struct BatchDialog {
    dialog: adw::Dialog,
    body: gtk::Label,
    error: gtk::Label,
    accept: gtk::Button,
    cancel: gtk::Button,
    /// `None` for clean completed: that operation never deletes files.
    delete_files: Option<gtk::CheckButton>,
    checkbox_label: Option<String>,
    kind: BatchKind,
    /// The accept label before the request replaced it with "Deleting…".
    accept_label: String,
    waiting: Cell<bool>,
}

/// Widgets of the detail page of one download.
struct DetailPage {
    task_id: String,
    page: adw::NavigationPage,
    filename: gtk::Label,
    path: gtk::Label,
    state: gtk::Label,
    progress: gtk::ProgressBar,
    percent: gtk::Label,
    speed: gtk::Label,
    eta: gtk::Label,
    size: gtk::Label,
    error: gtk::Label,
    segments: SegmentaSegmentView,
    segment_label: gtk::Label,
    pause: gtk::Button,
    resume: gtk::Button,
    cancel: gtk::Button,
    delete: gtk::Button,
    keep: gtk::Button,
    refresh: gtk::Button,
    extract_password: gtk::Button,
    open_folder: gtk::Button,
    /// Package membership editor (Fase 3): position 0 is "no package".
    package_dropdown: gtk::DropDown,
    /// Package id per dropdown position, parallel to the dropdown model.
    package_ids: Vec<Option<String>>,
}

impl SegmentaWindow {
    /// Builds the window and starts loading from `client`.
    pub fn new(app: &adw::Application, client: Arc<dyn Client>) -> SegmentaWindow {
        let builder = adw::ApplicationWindow::builder()
            .application(app)
            .title("Segmenta")
            .default_width(980)
            .default_height(680);
        let window = builder.build();

        let list_store = gtk::gio::ListStore::new::<gtk::glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::new(Some(list_store.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        let list_view =
            gtk::ListView::new(Some(selection.clone()), None::<gtk::SignalListItemFactory>);

        // No spinner widget at all: the X11 captures kept showing a spinning glyph over a
        // fully loaded list, and a widget that does not exist cannot paint. The state is
        // carried by the label, which is honest and testable.
        let loading = gtk::Box::new(gtk::Orientation::Vertical, 12);
        loading.set_valign(gtk::Align::Center);
        loading.set_halign(gtk::Align::Center);
        let loading_label = gtk::Label::new(Some(tr(locale(), Msg::Loading)));
        loading_label.add_css_class("dim-label");
        loading.append(&loading_label);

        // Nothing in this app sets a busy cursor; an inherited one from the session would
        // paint a ring at the pointer, which is what the X11 capture showed.
        window.set_cursor_from_name(Some("default"));

        let truncation_label = gtk::Label::new(None);
        truncation_label.set_xalign(0.0);
        truncation_label.set_wrap(true);
        truncation_label.set_margin_top(6);
        truncation_label.set_margin_bottom(6);
        truncation_label.set_margin_start(12);
        truncation_label.set_margin_end(12);
        truncation_label.add_css_class("dim-label");
        truncation_label.set_visible(false);

        // Destructive actions start disabled: there is no completed task and no
        // selection until the daemon answers.
        let clean_action = gtk::gio::SimpleAction::new("clean-completed", None);
        clean_action.set_enabled(false);
        let delete_selection_action = gtk::gio::SimpleAction::new("delete-selected", None);
        delete_selection_action.set_enabled(false);
        let multi_select_action = gtk::gio::SimpleAction::new_stateful(
            "multi-select",
            None,
            &gtk::glib::Variant::from(false),
        );

        let inner = Rc::new(Inner {
            app: app.clone(),
            client,
            window: window.clone(),
            toast_overlay: adw::ToastOverlay::new(),
            nav: adw::NavigationView::new(),
            stack: gtk::Stack::new(),
            list_view,
            list_store,
            selection,
            filter_list: gtk::ListBox::new(),
            queue_list: gtk::ListBox::new(),
            packages_list: gtk::ListBox::new(),
            packages: std::cell::RefCell::new(Vec::new()),
            queue_group: gtk::Box::new(gtk::Orientation::Vertical, 6),
            count_labels: RefCell::new(Vec::new()),
            empty_page: adw::StatusPage::new(),
            error_page: adw::StatusPage::new(),
            search_bar: gtk::SearchBar::new(),
            search_toggle: gtk::ToggleButton::new(),
            focus_attempts: std::rc::Rc::new(std::cell::Cell::new(0)),
            vpn_badge: gtk::Button::new(),
            vpn_state: std::cell::RefCell::new(None),
            preferences_requested: std::cell::Cell::new(false),
            remote_dialog: std::cell::RefCell::new(None),
            rss_panel: std::cell::RefCell::new(None),
            stats_panel: std::cell::RefCell::new(None),
            store: RefCell::new(crate::model::DownloadStore::default()),
            filter: Cell::new(Filter::All),
            query: RefCell::new(String::new()),
            queue: RefCell::new(None),
            package: RefCell::new(None),
            rebuilding_packages: Cell::new(false),
            package_dialog: RefCell::new(None),
            queues: RefCell::new(Vec::new()),
            snapshot_total: Cell::new(None),
            snapshot_total_exact: Cell::new(false),
            truncation_label,
            rebuilding_queues: Cell::new(false),
            view_state: RefCell::new(ViewState::Loading),
            loading_page: loading.clone(),
            add_dialog: RefCell::new(None),
            confirm_dialog: RefCell::new(None),
            batch_dialog: RefCell::new(None),
            extract_password_dialog: RefCell::new(None),
            selected: RefCell::new(BTreeSet::new()),
            multi_select: Cell::new(false),
            clean_action,
            delete_selection_action,
            multi_select_action,
            last_clean_report: RefCell::new(None),
            last_delete_report: RefCell::new(None),
            last_error: RefCell::new(None),
            settings: RefCell::new(Settings::default()),
            bus: RequestBus::new(),
            pending: RefCell::new(Vec::new()),
            detail: RefCell::new(None),
            click_intent: std::cell::Cell::new(false),
            connected: Cell::new(false),
            closed: Cell::new(false),
            tray_active: Cell::new(false),
            daemon_version: RefCell::new(None),
            update_banner: adw::Banner::builder().revealed(false).build(),
            update_status: RefCell::new(None),
            update_toasted: RefCell::new(None),
            update_dialog: RefCell::new(None),
        });

        inner.build_layout();
        inner.install_actions();
        inner.install_shortcuts();
        inner.start_tick();
        window.present();

        let handle = SegmentaWindow(Rc::clone(&inner));
        inner.initial_load();
        handle
    }

    /// Underlying GTK window.
    pub fn window(&self) -> adw::ApplicationWindow {
        self.0.window.clone()
    }

    /// Rows currently painted by the list, in display order.
    pub fn rows(&self) -> Vec<DownloadItem> {
        list_items(&self.0.list_store)
    }

    /// Sidebar counters computed from the loaded snapshot.
    pub fn counts(&self) -> crate::model::Counts {
        self.0.store.borrow().counts()
    }

    /// Queue names painted in the sidebar, in the daemon's `queue.list` order.
    pub fn queue_names(&self) -> Vec<String> {
        self.0.queue_names()
    }

    /// Whether the queue sidebar is painted at all.
    pub fn queues_visible(&self) -> bool {
        self.0.queue_group.is_visible()
    }

    /// Notice painted when the download snapshot is capped, with the real total.
    pub fn truncation_notice(&self) -> Option<String> {
        self.0.truncation_notice()
    }

    /// State of the content area.
    pub fn view_state(&self) -> ViewState {
        self.0.view_state.borrow().clone()
    }

    /// Drop the connection, reconnect and reload the list (the error page action).
    pub fn retry(&self) {
        self.0.retry_connection();
    }

    /// Text currently shown on the error page (startup tests).
    pub fn error_description(&self) -> Option<String> {
        self.0.error_page.description().map(|text| text.to_string())
    }

    pub fn filter(&self) -> Filter {
        self.0.filter.get()
    }

    pub fn set_filter(&self, filter: Filter) {
        self.0.set_filter(filter, true);
    }

    /// Selects the row of `task_id`, opening its detail page.
    /// Select a row the way a click does: the list takes focus, then the row is
    /// selected, and only then does the detail open. Pointer hover never focuses.
    /// Bring Segmenta forward with one task focused: no filter, no search, detail open.
    ///
    /// This is the entry point the extension, the CLI and `--show-task` share, so a
    /// download added from anywhere is visible instead of hidden behind a filter.
    pub fn focus_task(&self, task_id: &str) -> bool {
        self.set_filter(Filter::All);
        self.set_query("");
        if let Some(entry) = self.0.search_bar.child().and_downcast::<gtk::SearchEntry>() {
            entry.set_text("");
        }
        let focused = self.click_task(task_id);
        self.window().present();
        focused
    }

    pub fn click_task(&self, task_id: &str) -> bool {
        self.0.list_view.grab_focus();
        self.0.click_intent.set(true);
        let selected = self.select_task(task_id);
        self.0.click_intent.set(false);
        selected
    }

    pub fn select_task(&self, task_id: &str) -> bool {
        let Some(index) = self.0.index_of(task_id) else {
            return false;
        };
        self.0.selection.set_selected(index);
        true
    }

    /// Row behind the open detail page.
    pub fn detail(&self) -> Option<DownloadItem> {
        let task_id = self
            .0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.task_id.clone())?;
        self.0.store.borrow().get(&task_id).cloned()
    }

    /// Fraction the detail page's progress bar is painting right now.
    ///
    /// Read from the widget and not from the model: a test that asks the store would
    /// pass while the user keeps looking at a frozen bar.
    pub fn detail_progress_fraction(&self) -> Option<f64> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.progress.fraction())
    }

    /// Whether the detail progress bar is painting an unknown size as a pulse.
    pub fn detail_progress_indeterminate(&self) -> Option<bool> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.progress.has_css_class(INDETERMINATE_CLASS))
    }

    /// Text painted inside the detail progress bar (the bytes when the size is unknown).
    pub fn detail_progress_text(&self) -> Option<String> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .and_then(|detail| detail.progress.text().map(|text| text.to_string()))
    }

    /// Label of the percent chip next to the detail progress bar.
    pub fn detail_percent_label(&self) -> Option<String> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.percent.label().to_string())
    }

    /// Fractions painted by the progress bars of the visible list rows, in paint order.
    pub fn row_progress_fractions(&self) -> Vec<f64> {
        let mut fractions = Vec::new();
        collect_progress_bars(self.0.list_view.upcast_ref::<gtk::Widget>(), &mut fractions);
        fractions
    }

    /// Dedicated speed labels of the visible list rows, in paint order.
    pub fn row_speed_labels(&self) -> Vec<String> {
        let mut speeds = Vec::new();
        collect_speed_labels(self.0.list_view.upcast_ref::<gtk::Widget>(), &mut speeds);
        speeds
    }

    /// Whether any visible list row is painting an unknown size as a pulse.
    pub fn row_progress_indeterminate(&self) -> bool {
        let mut bars = Vec::new();
        collect_indeterminate_bars(self.0.list_view.upcast_ref::<gtk::Widget>(), &mut bars);
        !bars.is_empty()
    }

    /// Whether the detail page shows the extraction-password action.
    pub fn detail_extract_password_visible(&self) -> Option<bool> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.extract_password.is_visible())
    }

    /// Click the detail page's extraction-password action.
    pub fn click_detail_extract_password(&self) -> bool {
        let Some(detail) = self
            .0
            .detail
            .borrow()
            .as_ref()
            .map(|d| d.extract_password.clone())
        else {
            return false;
        };
        detail.emit_clicked();
        true
    }

    /// Whether the detail page shows the refresh-link action
    /// (Fase 5, item 2: failed or paused tasks only).
    pub fn detail_refresh_visible(&self) -> Option<bool> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.refresh.is_visible())
    }

    /// Click the detail page's refresh-link action.
    pub fn click_detail_refresh(&self) -> bool {
        let Some(detail) = self.0.detail.borrow().as_ref().map(|d| d.refresh.clone()) else {
            return false;
        };
        detail.emit_clicked();
        true
    }

    /// Whether the extraction-password dialog is open.
    pub fn extract_password_dialog_open(&self) -> bool {
        self.0.extract_password_dialog.borrow().is_some()
    }

    /// Type into the extraction-password dialog's hidden field.
    pub fn set_extract_password_text(&self, text: &str) -> bool {
        let binding = self.0.extract_password_dialog.borrow();
        let Some(dialog) = binding.as_ref() else {
            return false;
        };
        dialog.entry.set_text(text);
        true
    }

    /// Accept the extraction-password dialog.
    pub fn accept_extract_password(&self) -> bool {
        self.0.accept_extract_password_dialog()
    }

    /// The error currently shown inside the extraction-password dialog.
    pub fn extract_password_error(&self) -> Option<String> {
        self.0
            .extract_password_dialog
            .borrow()
            .as_ref()
            .filter(|dialog| dialog.error.is_visible())
            .map(|dialog| dialog.error.label().to_string())
    }

    /// Number of blocks the detail segment bar is painting.
    pub fn detail_segment_count(&self) -> Option<usize> {
        self.0
            .detail
            .borrow()
            .as_ref()
            .map(|detail| detail.segments.segments())
    }

    /// Asks the daemon for a fresh list.
    pub fn reload(&self) {
        self.0.reload_all();
    }

    /// Opens the "add download" dialog.
    pub fn open_add_dialog(&self) {
        let settings = self.0.settings.borrow().clone();
        let defaults = add_dialog::AddDefaults {
            destination_dir: settings.download_dir.clone(),
            connections: settings.max_connections.clamp(1, 32),
            clip_monitor_enabled: settings.clip_monitor_enabled,
        };
        let window = self.0.window.clone();
        let client = Arc::clone(&self.0.client);
        let handle = self.clone();
        let dialog = add_dialog::present(
            &window,
            client,
            defaults,
            Rc::new(move |filename: String| {
                handle
                    .0
                    .toast(&tr(locale(), Msg::ToastAdded).replace("{filename}", &filename));
                handle.0.reload_all();
            }),
        );
        *self.0.add_dialog.borrow_mut() = Some(dialog);
    }

    /// Whether the "add download" dialog is open (used by the action tests).
    pub fn add_dialog_open(&self) -> bool {
        self.0
            .add_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.is_visible())
            .unwrap_or(false)
    }

    /// Close the "add download" dialog without sending anything.
    pub fn close_add_dialog(&self) {
        if let Some(dialog) = self.0.add_dialog.borrow_mut().take() {
            dialog.close();
        }
    }

    /// Set the search text the way the search entry does.
    pub fn set_query(&self, query: &str) {
        *self.0.query.borrow_mut() = query.to_string();
        self.0.refill();
    }

    /// Toggle the search bar (the `win.search` action body).
    pub fn toggle_search(&self) {
        let visible = !self.0.search_bar.is_search_mode();
        self.0.search_bar.set_search_mode(visible);
        if visible {
            self.0.focus_search();
        }
    }

    /// Packages currently painted in the sidebar, as `(name, downloads)`.
    pub fn packages(&self) -> Vec<(String, u32)> {
        self.0
            .packages
            .borrow()
            .iter()
            .map(|package| (package.name.clone(), package.downloads))
            .collect()
    }

    /// Reload the package section from the daemon.
    pub fn reload_packages(&self) {
        self.0.refresh_packages();
    }

    /// Select one package by its index in the daemon's order, the way a click does.
    /// Row 0 of the list is "all packages", so the visual row is the index plus one.
    pub fn select_package(&self, index: i32) {
        self.0
            .packages_list
            .select_row(self.0.packages_list.row_at_index(index + 1).as_ref());
    }

    /// Names of the paired remote devices, while the dialog is open (Fase 3).
    pub fn remote_device_names(&self) -> Vec<String> {
        self.0
            .remote_dialog
            .borrow()
            .as_ref()
            .map(|dialog| {
                dialog
                    .devices
                    .borrow()
                    .iter()
                    .map(|device| device.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Revoke one paired device by its index in the dialog's list (Fase 3).
    pub fn click_remote_device_revoke(&self, index: usize) {
        if let Some(dialog) = self.0.remote_dialog.borrow().as_ref() {
            crate::remote_dialog::revoke_device(dialog, &self.0.client, index);
        }
    }

    /// Run a collective action on the selected package.
    pub fn package_action(&self, action: &str) {
        self.0.run_package_action(action);
    }

    /// Press the magnifier the way a mouse click does.
    pub fn click_search_button(&self) {
        self.0.search_toggle.emit_clicked();
    }

    /// Open the RSS subscriptions panel.
    pub fn open_rss_dialog(&self) {
        if self.0.rss_panel.borrow().is_some() {
            return;
        }
        let panel = Rc::new(crate::rss_panel::RssPanel::build(&self.0.window));
        crate::rss_panel::reload(&panel, &self.0.client);
        let me = self.clone();
        panel
            .edit_button
            .connect_clicked(move |_| me.edit_selected_rss_feed());
        let me = self.clone();
        panel
            .add_button
            .connect_clicked(move |_| me.save_rss_form());
        panel.window.present();
        *self.0.rss_panel.borrow_mut() = Some(panel);
    }

    /// Whether the RSS panel is on screen.
    pub fn rss_dialog_open(&self) -> bool {
        self.0
            .rss_panel
            .borrow()
            .as_ref()
            .map(|panel| panel.window.is_visible())
            .unwrap_or(false)
    }

    /// Close the RSS panel.
    pub fn close_rss_dialog(&self) {
        if let Some(panel) = self.0.rss_panel.borrow_mut().take() {
            panel.window.close();
        }
    }

    /// Open the local statistics panel.
    pub fn open_stats_dialog(&self) {
        if self.0.stats_panel.borrow().is_some() {
            return;
        }
        let panel = Rc::new(crate::stats_panel::StatsPanel::build(&self.0.window));
        crate::stats_panel::reload(&panel, &self.0.client);
        panel.window.present();
        *self.0.stats_panel.borrow_mut() = Some(panel);
    }

    /// Whether the statistics panel is on screen.
    pub fn stats_dialog_open(&self) -> bool {
        self.0
            .stats_panel
            .borrow()
            .as_ref()
            .map(|panel| panel.window.is_visible())
            .unwrap_or(false)
    }

    /// Close the statistics panel.
    pub fn close_stats_dialog(&self) {
        if let Some(panel) = self.0.stats_panel.borrow_mut().take() {
            panel.window.close();
        }
    }

    /// Lines currently painted in the statistics panel.
    pub fn stats_lines(&self) -> Vec<String> {
        self.0
            .stats_panel
            .borrow()
            .as_ref()
            .map(|panel| panel.lines.borrow().clone())
            .unwrap_or_default()
    }

    /// The summary currently painted in the statistics panel.
    pub fn stats_data(&self) -> Option<crate::stats_panel::StatsData> {
        self.0
            .stats_panel
            .borrow()
            .as_ref()
            .and_then(|panel| panel.data.borrow().clone())
    }

    /// Rows currently painted in the RSS panel.
    pub fn rss_rows(&self) -> Vec<crate::rss_panel::RssRow> {
        self.0
            .rss_panel
            .borrow()
            .as_ref()
            .map(|panel| panel.rows.borrow().clone())
            .unwrap_or_default()
    }

    /// Message shown when the last check failed.
    pub fn rss_error(&self) -> Option<String> {
        self.0
            .rss_panel
            .borrow()
            .as_ref()
            .filter(|panel| panel.error.is_visible())
            .map(|panel| panel.error.label().to_string())
    }

    /// Select one subscription by index.
    pub fn select_rss_feed(&self, index: i32) {
        if let Some(panel) = self.0.rss_panel.borrow().as_ref() {
            panel
                .list
                .select_row(panel.list.row_at_index(index).as_ref());
        }
    }

    /// Run `rss.check_now` and show whatever failed.
    pub fn click_rss_check(&self) {
        let Some(panel) = self.0.rss_panel.borrow().as_ref().cloned() else {
            return;
        };
        let bus = RequestBus::new();
        bus.spawn(&self.0.client, "rss.check_now", json!({}));
        let panel_for_answer = Rc::clone(&panel);
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
            if let Some((_, result)) = bus.take().into_iter().next() {
                match result {
                    Ok(value) => panel_for_answer
                        .show_error(crate::rss_panel::check_message(&value).as_deref()),
                    Err(_) => panel_for_answer.show_error(Some("No se pudo consultar el daemon")),
                }
                return gtk::glib::ControlFlow::Break;
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    /// Add one subscription with the values the user typed.
    pub fn add_rss_feed(&self, name: &str, url: &str, filter: &str, destination: &str) {
        let Some(panel) = self.0.rss_panel.borrow().as_ref().cloned() else {
            return;
        };
        let params = json!({
            "url": url,
            "name": name,
            "filter": filter,
            "destination": destination,
        });
        match self.0.client.request("rss.feed.add", params) {
            Ok(_) => {
                panel.show_error(None);
                crate::rss_panel::reload(&panel, &self.0.client);
            }
            Err(err) => {
                panel.show_error(Some(&format!("No se pudo agregar: {}", err.ui_message())))
            }
        }
    }

    /// Load the selected subscription into the form to edit it.
    pub fn edit_selected_rss_feed(&self) {
        let Some(panel) = self.0.rss_panel.borrow().as_ref().cloned() else {
            return;
        };
        let index = panel
            .list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or(-1);
        if index < 0 {
            return;
        }
        let Some(row) = panel.rows.borrow().get(index as usize).cloned() else {
            return;
        };
        panel.preload(&row);
    }

    /// What the RSS form currently holds, when the panel is open:
    /// (name, url, filter, destination, interval).
    pub fn rss_form_values(&self) -> Option<(String, String, String, String, String)> {
        self.0
            .rss_panel
            .borrow()
            .as_ref()
            .map(|panel| panel.form_values())
    }

    /// Press the form's button: save the edit in course, or add a new
    /// subscription when the form is not editing any feed.
    pub fn save_rss_form(&self) {
        let Some(values) = self.rss_form_values() else {
            return;
        };
        let editing = self
            .0
            .rss_panel
            .borrow()
            .as_ref()
            .and_then(|panel| panel.editing_id());
        match editing {
            Some(_) => {
                let interval = values.4.trim().parse::<u32>().ok();
                self.update_rss_feed(&values.0, &values.1, &values.2, &values.3, interval);
            }
            None => self.add_rss_feed(&values.0, &values.1, &values.2, &values.3),
        }
    }

    /// Save the edited subscription through `rss.feed.update`.
    pub fn update_rss_feed(
        &self,
        name: &str,
        url: &str,
        filter: &str,
        destination: &str,
        interval_minutes: Option<u32>,
    ) {
        let Some(panel) = self.0.rss_panel.borrow().as_ref().cloned() else {
            return;
        };
        let Some(feed_id) = panel.editing_id() else {
            return;
        };
        let params = json!({
            "feed_id": feed_id,
            "url": url,
            "name": name,
            "filter": filter,
            "destination": destination,
            "interval_minutes": interval_minutes,
        });
        match self.0.client.request("rss.feed.update", params) {
            Ok(_) => {
                panel.show_error(None);
                panel.clear_editing();
                crate::rss_panel::reload(&panel, &self.0.client);
            }
            Err(err) => {
                panel.show_error(Some(&format!("No se pudo guardar: {}", err.ui_message())))
            }
        }
    }

    /// Remove the selected subscription.
    pub fn remove_selected_rss_feed(&self) {
        let Some(panel) = self.0.rss_panel.borrow().as_ref().cloned() else {
            return;
        };
        let index = panel
            .list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or(-1);
        if index < 0 {
            return;
        }
        let Some(row) = panel.rows.borrow().get(index as usize).cloned() else {
            return;
        };
        match self
            .0
            .client
            .request("rss.feed.remove", json!({ "feed_id": row.feed_id }))
        {
            Ok(_) => {
                panel.show_error(None);
                crate::rss_panel::reload(&panel, &self.0.client);
            }
            Err(err) => panel.show_error(Some(&format!("No se pudo quitar: {}", err.ui_message()))),
        }
    }

    /// Open the remote pairing dialog.
    pub fn open_remote_dialog(&self) {
        if self.0.remote_dialog.borrow().is_some() {
            return;
        }
        let dialog = Rc::new(crate::remote_dialog::RemoteDialog::build(&self.0.window));
        let client = Arc::clone(&self.0.client);

        let pair = dialog.pair.clone();
        let pairing = Rc::clone(&dialog.pairing);
        let token = Rc::clone(&dialog.token);
        let modules = Rc::clone(&dialog.qr_modules);
        let picture = dialog.picture.clone();
        let url_row = dialog.url_row.clone();
        let token_row = dialog.token_row.clone();
        let warning = dialog.warning.clone();
        let status = dialog.status.clone();
        pair.connect_clicked(move |_| {
            // A fresh bus per click: the closure runs many times, the bus is used once.
            let pair_bus = RequestBus::new();
            pair_bus.spawn(&client, "remote.enable", json!({}));
            let pairing = Rc::clone(&pairing);
            let token = Rc::clone(&token);
            let modules = Rc::clone(&modules);
            let picture = picture.clone();
            let url_row = url_row.clone();
            let token_row = token_row.clone();
            let warning = warning.clone();
            let status = status.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
                if let Some((_, Ok(value))) = pair_bus.take().into_iter().next() {
                    let url = value["pairing"].as_str().unwrap_or_default().to_string();
                    let secret = url.split("token=").nth(1).unwrap_or_default().to_string();
                    modules.set(crate::remote_dialog::paint_qr(&picture, &url));
                    url_row.set_text(&url);
                    url_row.set_visible(true);
                    token_row.set_text(&secret);
                    token_row.set_visible(true);
                    warning.set_visible(true);
                    status.set_label("Emparejado. Guarda el token antes de cerrar.");
                    *pairing.borrow_mut() = Some(url);
                    *token.borrow_mut() = Some(secret);
                    return gtk::glib::ControlFlow::Break;
                }
                gtk::glib::ControlFlow::Continue
            });
        });

        let revoke = dialog.revoke.clone();
        let revoke_client = Arc::clone(&self.0.client);
        let revoke_pairing = Rc::clone(&dialog.pairing);
        let revoke_token = Rc::clone(&dialog.token);
        let revoke_picture = dialog.picture.clone();
        let revoke_url = dialog.url_row.clone();
        let revoke_token_row = dialog.token_row.clone();
        let revoke_warning = dialog.warning.clone();
        let revoke_status = dialog.status.clone();
        revoke.connect_clicked(move |_| {
            revoke_client
                .request("remote.revoke", json!({}))
                .unwrap_or(serde_json::Value::Null);
            *revoke_pairing.borrow_mut() = None;
            *revoke_token.borrow_mut() = None;
            revoke_picture.set_visible(false);
            revoke_url.set_visible(false);
            revoke_token_row.set_visible(false);
            revoke_warning.set_visible(false);
            revoke_status.set_label("Control remoto apagado.");
        });

        let pair_code = dialog.pair_code.clone();
        let code_client = Arc::clone(&self.0.client);
        let code_pairing = Rc::clone(&dialog.pairing);
        let code_token = Rc::clone(&dialog.token);
        let code_url = dialog.url_row.clone();
        let code_token_row = dialog.token_row.clone();
        let code_warning = dialog.warning.clone();
        let code_status = dialog.status.clone();
        pair_code.connect_clicked(move |_| {
            // Per-device pairing (Fase 3): `remote.pair.code` mints a short code
            // the device redeems, instead of sharing the legacy session token.
            let code_bus = RequestBus::new();
            code_bus.spawn(
                &code_client,
                "remote.pair.code",
                json!({ "name": "Segmenta" }),
            );
            let code_pairing = Rc::clone(&code_pairing);
            let code_token = Rc::clone(&code_token);
            let code_url = code_url.clone();
            let code_token_row = code_token_row.clone();
            let code_warning = code_warning.clone();
            let code_status = code_status.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
                if let Some((_, Ok(value))) = code_bus.take().into_iter().next() {
                    let code = value["code"].as_str().unwrap_or_default().to_string();
                    let url = value["pairing_url"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    code_url.set_text(&url);
                    code_url.set_visible(true);
                    code_token_row.set_text(&code);
                    code_token_row.set_visible(true);
                    code_warning.set_visible(true);
                    code_status.set_label("Código de emparejamiento listo: válido por 10 minutos.");
                    *code_pairing.borrow_mut() = Some(url);
                    *code_token.borrow_mut() = Some(code);
                    return gtk::glib::ControlFlow::Break;
                }
                gtk::glib::ControlFlow::Continue
            });
        });

        crate::remote_dialog::refresh(&dialog, &self.0.client);
        crate::remote_dialog::refresh_devices(&dialog, &self.0.client);
        dialog.window.present();
        *self.0.remote_dialog.borrow_mut() = Some(dialog);
    }

    /// Whether the pairing dialog is on screen.
    pub fn remote_dialog_open(&self) -> bool {
        self.0
            .remote_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.window.is_visible())
            .unwrap_or(false)
    }

    /// Close the pairing dialog.
    pub fn close_remote_dialog(&self) {
        if let Some(dialog) = self.0.remote_dialog.borrow_mut().take() {
            dialog.window.close();
        }
    }

    /// The pairing URL, while it is still on screen.
    pub fn remote_pairing_url(&self) -> Option<String> {
        self.0
            .remote_dialog
            .borrow()
            .as_ref()
            .and_then(|dialog| dialog.pairing.borrow().clone())
    }

    /// Whether the token is currently visible to the user.
    pub fn remote_token_shown(&self) -> bool {
        self.0
            .remote_dialog
            .borrow()
            .as_ref()
            .and_then(|dialog| dialog.token.borrow().clone())
            .is_some()
    }

    /// Whether a QR matrix was painted.
    pub fn remote_qr_ready(&self) -> bool {
        self.0
            .remote_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.qr_modules.get() > 0)
            .unwrap_or(false)
    }

    /// Whether the one-time warning is visible.
    pub fn remote_warning_shown(&self) -> bool {
        self.0
            .remote_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.warning.is_visible())
            .unwrap_or(false)
    }

    /// Press the pairing button, the way a mouse click does.
    pub fn click_remote_pair(&self) {
        if let Some(dialog) = self.0.remote_dialog.borrow().as_ref() {
            dialog.pair.emit_clicked();
        }
    }

    /// Press the pair-code button, the way a mouse click does (Fase 3).
    pub fn click_remote_pair_code(&self) {
        if let Some(dialog) = self.0.remote_dialog.borrow().as_ref() {
            dialog.pair_code.emit_clicked();
        }
    }

    /// Press the revoke button, the way a mouse click does.
    pub fn click_remote_revoke(&self) {
        if let Some(dialog) = self.0.remote_dialog.borrow().as_ref() {
            dialog.revoke.emit_clicked();
        }
    }

    /// Text of the VPN pill, or `None` when it is hidden.
    pub fn vpn_badge(&self) -> Option<String> {
        self.0
            .vpn_state
            .borrow()
            .as_ref()
            .map(|(text, _level)| text.clone())
    }

    /// Severity painted by the pill: `ok`, `warning` or `error`.
    pub fn vpn_badge_level(&self) -> Option<String> {
        self.0
            .vpn_state
            .borrow()
            .as_ref()
            .map(|(_text, level)| level.clone())
    }

    /// Reload the VPN pill from the daemon.
    pub fn reload_vpn(&self) {
        self.0.reload_vpn();
    }

    /// Press the pill, the way a mouse click does.
    pub fn click_vpn_badge(&self) {
        self.0.vpn_badge.emit_clicked();
    }

    /// Whether the preferences were opened at least once.
    ///
    /// The dialog itself is covered by its own tests; what a click on the pill must prove
    /// is that the shortcut reaches it, and `active_window` is useless under Xvfb because
    /// no window manager ever activates a window.
    pub fn preferences_requested(&self) -> bool {
        self.0.preferences_requested.get()
    }

    /// How many times the search entry was asked to take the caret.
    pub fn search_focus_attempts(&self) -> u32 {
        self.0.focus_attempts.get()
    }

    /// Whether the toggle shows the search as active.
    pub fn search_button_active(&self) -> bool {
        self.0.search_toggle.is_active()
    }

    /// Whether the search bar widget is visible to the layout.
    ///
    /// GtkSearchBar reveals its content from `search-mode-enabled`; the widget itself must
    /// stay visible, which is what the toggle relies on.
    pub fn search_bar_visible(&self) -> bool {
        self.0.search_bar.is_visible()
    }

    /// Whether the loading page is still part of the stack (it is detached once the
    /// first Ready state is painted).
    pub fn loading_page_attached(&self) -> bool {
        self.0.stack.child_by_name("loading").is_some()
    }

    /// Whether the search bar is open.
    pub fn search_active(&self) -> bool {
        self.0.search_bar.is_search_mode()
    }

    /// Detail actions currently offered for the selected task.
    /// Label of the state pill for the open detail, with quarantine as its own state.
    pub fn detail_state(&self) -> Option<String> {
        let item = self.detail()?;
        Some(if item.is_quarantined() {
            tr(locale(), Msg::StatusQuarantined).to_string()
        } else {
            item.status.label(locale()).to_string()
        })
    }

    /// Path shown for the open detail: the quarantine copy when the daemon moved it.
    pub fn detail_path(&self) -> Option<String> {
        self.detail().map(|item| item.display_path().to_string())
    }

    /// Quarantine notice for the open detail, or `None` when nothing was quarantined.
    pub fn detail_quarantine(&self) -> Option<String> {
        let item = self.detail()?;
        if !item.is_quarantined() {
            return None;
        }
        Some(tr(locale(), Msg::QuarantineFile).replacen("{}", item.display_path(), 1))
    }

    pub fn detail_actions(&self) -> Vec<String> {
        let Some(item) = self.detail() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        if item.status.can_pause() {
            actions.push("pause".to_string());
        }
        if item.status.can_resume() {
            actions.push("resume".to_string());
        }
        if item.status.can_cancel() {
            actions.push("cancel".to_string());
        }
        if item.status.can_delete() {
            actions.push("delete".to_string());
        }
        if item.status.can_keep() {
            actions.push("keep".to_string());
        }
        // A quarantined file is no longer in the downloads folder: offering to open it
        // there would point at something the daemon already moved away.
        if !item.final_path.is_empty() && !item.is_quarantined() {
            actions.push("open_folder".to_string());
        }
        actions
    }

    /// Ask for confirmation to delete the selected task (does not mutate anything).
    pub fn begin_delete(&self) {
        self.0.begin_delete_selected();
    }

    /// Whether "Limpiar completadas" is offered right now.
    ///
    /// It mirrors the real action sensitivity, so a disabled menu entry can never be
    /// reported as available.
    pub fn clean_completed_enabled(&self) -> bool {
        self.0.clean_action.is_enabled()
    }

    /// Ask for confirmation to clean the completed tasks (never deletes a file).
    pub fn begin_clean_completed(&self) {
        self.0.begin_clean_completed();
    }

    /// Whether the batch confirmation dialog is open (clean or delete).
    /// Whether the confirmation is still waiting for its answer.
    pub fn confirm_waiting(&self) -> bool {
        self.0
            .batch_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.waiting.get())
            .unwrap_or(false)
    }

    pub fn confirm_dialog_open(&self) -> bool {
        self.0
            .batch_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.dialog.is_visible())
            .unwrap_or(false)
    }

    /// Body text of the open batch confirmation, for accessibility and tests.
    pub fn confirm_body(&self) -> Option<String> {
        self.0
            .batch_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.body.label().to_string())
    }

    /// Counts shown by the open delete confirmation.
    pub fn confirm_summary(&self) -> Option<DeleteSelectionSummary> {
        let dialog = self.0.batch_dialog.borrow();
        match dialog.as_ref().map(|dialog| &dialog.kind) {
            Some(BatchKind::DeleteSelection { summary, .. }) => Some(*summary),
            _ => None,
        }
    }

    /// State of the "delete the files too" checkbox, or `None` when the operation
    /// has no such checkbox (cleaning completed tasks never deletes files).
    pub fn confirm_delete_files(&self) -> Option<bool> {
        let dialog = self.0.batch_dialog.borrow();
        dialog
            .as_ref()
            .and_then(|dialog| dialog.delete_files.as_ref())
            .map(|check| check.is_active())
    }

    /// Checks or unchecks the "delete the files too" checkbox.
    pub fn set_confirm_delete_files(&self, active: bool) {
        let dialog = self.0.batch_dialog.borrow();
        if let Some(check) = dialog
            .as_ref()
            .and_then(|dialog| dialog.delete_files.as_ref())
        {
            check.set_active(active);
        }
    }

    /// Label of the "delete the files too" checkbox.
    pub fn confirm_checkbox_label(&self) -> Option<String> {
        self.0
            .batch_dialog
            .borrow()
            .as_ref()
            .and_then(|dialog| dialog.checkbox_label.clone())
    }

    /// Answers the open batch confirmation with its accept action.
    ///
    /// Returns `false` when no dialog is open or a request is already in flight.
    pub fn accept_confirmation(&self) -> bool {
        self.0.accept_batch_dialog()
    }

    /// What the keyboard default does: the safe answer, cancelling the dialog.
    pub fn press_confirm_default(&self) {
        self.0.dismiss_batch_dialog();
    }

    /// Whether multi-selection mode is on.
    pub fn multi_select_enabled(&self) -> bool {
        self.0.multi_select.get()
    }

    /// Turns the explicit multi-selection mode on or off.
    pub fn set_multi_select(&self, enabled: bool) {
        self.0.set_multi_select(enabled);
    }

    /// Checks or unchecks one task. Returns `false` for a task that is not listed.
    pub fn set_task_selected(&self, task_id: &str, selected: bool) -> bool {
        self.0.set_task_selected(task_id, selected)
    }

    /// Checked task ids in list order.
    pub fn selected_task_ids(&self) -> Vec<String> {
        self.0.selected_task_ids()
    }

    /// Number of files the selection would touch.
    pub fn selection_file_count(&self) -> usize {
        self.0
            .store
            .borrow()
            .selection_summary(&self.0.selected_task_ids())
            .files
    }

    /// Ask for confirmation to delete every checked task.
    pub fn begin_delete_selection(&self) {
        self.0.begin_delete_selection();
    }

    /// Last answer of `download.clean_completed`.
    pub fn last_clean_report(&self) -> Option<CleanCompletedReport> {
        self.0.last_clean_report.borrow().clone()
    }

    /// Last answer of `download.delete_many`.
    pub fn last_delete_report(&self) -> Option<BatchDeleteReport> {
        self.0.last_delete_report.borrow().clone()
    }

    /// Whether a confirmation dialog is waiting for an answer.
    pub fn confirmation_pending(&self) -> bool {
        self.0
            .confirm_dialog
            .borrow()
            .as_ref()
            .map(|dialog| dialog.is_visible())
            .unwrap_or(false)
    }

    /// Dismiss the pending confirmation without accepting it.
    pub fn dismiss_confirmation(&self) {
        if let Some(dialog) = self.0.confirm_dialog.borrow_mut().take() {
            dialog.force_close();
        }
    }

    /// Actions the window exposes (menu and toolbar wiring).
    pub fn action_names(&self) -> Vec<String> {
        self.0
            .window
            .list_actions()
            .into_iter()
            .map(|name| name.to_string())
            .collect()
    }

    /// Sets whether the system tray is active for this application window.
    pub fn set_tray_active(&self, active: bool) {
        self.0.tray_active.set(active);
    }

    /// Whether the system tray is currently active.
    pub fn is_tray_active(&self) -> bool {
        self.0.tray_active.get()
    }

    /// Pauses a task from the tray or an external trigger.
    pub fn pause_task(&self, task_id: &str) {
        self.0.request(
            "download.pause",
            json!({ "task_id": task_id }),
            Pending::Pause(task_id.to_string()),
        );
    }

    /// Resumes a task from the tray or an external trigger.
    pub fn resume_task(&self, task_id: &str) {
        self.0.request(
            "download.resume",
            json!({ "task_id": task_id }),
            Pending::Resume(task_id.to_string()),
        );
    }

    /// Cancels a task from the tray or an external trigger.
    pub fn cancel_task(&self, task_id: &str) {
        self.0.request(
            "download.cancel",
            json!({ "task_id": task_id, "delete_file": false }),
            Pending::Cancel(task_id.to_string()),
        );
    }

    /// Resolves the currently active task according to tray selection rules.
    pub fn active_task(&self) -> Option<DownloadItem> {
        // The cached model only refreshes while the window is on screen, and the tray
        // must keep working with the window hidden. Ask the daemon, which is the source
        // of truth, and fall back to the cache if the call fails.
        let fresh = self.0.client.request(
            "download.list",
            json!({ "filter": "all", "limit": LIST_LIMIT, "offset": 0 }),
        );
        if let Ok(value) = fresh {
            if let Ok(items) = serde_json::from_value::<Vec<DownloadItem>>(value) {
                let (task, _) = crate::tray::select_active_task(&items);
                return task.cloned();
            }
        }
        let store = self.0.store.borrow();
        let (task, _) = crate::tray::select_active_task(store.items());
        task.cloned()
    }

    /// Pauses the currently active task from the tray or an external trigger.
    ///
    /// If there is no active task or it cannot be paused, does nothing and does not error.
    pub fn pause_active_task(&self) {
        if let Some(task) = self.active_task() {
            if task.status.can_pause() {
                self.pause_task(&task.task_id);
            }
        }
    }

    /// Resumes the currently active task from the tray or an external trigger.
    ///
    /// If there is no active task or it cannot be resumed, does nothing and does not error.
    pub fn resume_active_task(&self) {
        if let Some(task) = self.active_task() {
            if task.status.can_resume() {
                self.resume_task(&task.task_id);
            }
        }
    }

    /// Cancels the currently active task from the tray or an external trigger.
    ///
    /// If there is no active task or it cannot be cancelled, does nothing and does not error.
    pub fn cancel_active_task(&self) {
        if let Some(task) = self.active_task() {
            if task.status.can_cancel() {
                self.cancel_task(&task.task_id);
            }
        }
    }

    /// Dispatches a tray command against this window and its model.
    pub fn handle_tray_command(&self, cmd: crate::tray::TrayCommand) {
        match cmd {
            crate::tray::TrayCommand::Open => {
                self.0.window.set_visible(true);
                self.0.window.present();
            }
            crate::tray::TrayCommand::Pause => {
                self.pause_active_task();
            }
            crate::tray::TrayCommand::Resume => {
                self.resume_active_task();
            }
            crate::tray::TrayCommand::Cancel => {
                self.cancel_active_task();
            }
            crate::tray::TrayCommand::Preferences => {
                self.0.window.set_visible(true);
                self.0.window.present();
                self.open_preferences();
            }
            crate::tray::TrayCommand::Quit => {
                self.set_tray_active(false);
                if let Some(app) = self.0.window.application() {
                    app.quit();
                }
            }
        }
    }

    /// Opens the preferences dialog.
    pub fn open_preferences(&self) {
        self.0.preferences_requested.set(true);
        let settings = self.0.settings.borrow().clone();
        let handle = self.clone();
        prefs::present(
            &self.0.window,
            Arc::clone(&self.0.client),
            settings,
            Rc::new(move |updated: Settings| {
                *handle.0.settings.borrow_mut() = updated;
                handle.0.apply_settings_to_ui();
                // A VPN interface change must show up in the header without a restart.
                handle.0.reload_vpn();
            }),
        );
    }

    /// Opens the "about" dialog.
    pub fn show_about(&self) {
        let about = adw::AboutDialog::builder()
            .application_name("Segmenta")
            .application_icon(APP_ID)
            .developer_name("Wilkin Barban Rosabal")
            .developers(["Wilkin Barban Rosabal"])
            .version(env!("CARGO_PKG_VERSION"))
            .website("https://github.com/wilkin-barban/Segmenta")
            .issue_url("https://github.com/wilkin-barban/Segmenta/issues")
            .license_type(gtk::License::Gpl30)
            .comments("Gestor de descargas segmentadas para GNOME")
            .build();
        about.present(Some(&self.0.window));
    }
}

impl Inner {
    /// Ask the daemon for the VPN state and paint the pill.
    fn reload_vpn(self: &Rc<Self>) {
        let bus = crate::client::RequestBus::new();
        bus.spawn(&self.client, "vpn.status", json!({}));
        let handle = Rc::downgrade(self);
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
            let Some(inner) = handle.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if let Some((_, Ok(value))) = bus.take().into_iter().next() {
                inner.apply_vpn(value);
                return gtk::glib::ControlFlow::Break;
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    /// Paint the pill from one `vpn.status` answer.
    fn apply_vpn(&self, value: serde_json::Value) {
        let state = value["state"].as_str().unwrap_or("none");
        let interface = value["interface"].as_str().unwrap_or("");
        let (text, level) = match state {
            "active" => (format!("VPN activa ({interface})"), "ok"),
            "down" => (format!("VPN caída ({interface})"), "warning"),
            "missing" => (format!("VPN ausente ({interface})"), "warning"),
            "invalid" => (format!("VPN mal configurada ({interface})"), "error"),
            // No interface: the pill is not shown at all, so nothing suggests protection.
            _ => {
                *self.vpn_state.borrow_mut() = None;
                self.vpn_badge.set_visible(false);
                return;
            }
        };
        self.vpn_badge.set_label(&text);
        for class in ["ok", "warning", "error"] {
            self.vpn_badge.remove_css_class(class);
        }
        self.vpn_badge.add_css_class(level);
        self.vpn_badge.set_tooltip_text(Some(&text));
        self.vpn_badge.set_visible(true);
        *self.vpn_state.borrow_mut() = Some((text, level.to_string()));
    }

    /// Ask the daemon for the packages and rebuild the sidebar section.
    fn refresh_packages(self: &Rc<Self>) {
        let bus = crate::client::RequestBus::new();
        bus.spawn(&self.client, "package.list", json!({}));
        let handle = Rc::downgrade(self);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
            let Some(inner) = handle.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if let Some((_, Ok(value))) = bus.take().into_iter().next() {
                let rows: Vec<crate::model::PackageRow> =
                    serde_json::from_value::<Vec<crate::model::PackageRow>>(value)
                        .unwrap_or_default();
                inner.fill_packages(rows);
                return gtk::glib::ControlFlow::Break;
            }
            if std::time::Instant::now() >= deadline {
                return gtk::glib::ControlFlow::Break;
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    /// Replace the package rows and keep the list consistent.
    ///
    /// Row 0 is always "all packages" (it clears the Fase 3 filter); the daemon's
    /// packages follow in their own order, so a package index in the public test
    /// surface is a row index minus one.
    fn fill_packages(&self, rows: Vec<crate::model::PackageRow>) {
        self.rebuilding_packages.set(true);
        while let Some(child) = self.packages_list.row_at_index(0) {
            self.packages_list.remove(&child);
        }
        let all_row = gtk::ListBoxRow::new();
        let all_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let all_name = gtk::Label::new(Some(tr(locale(), Msg::AllPackages)));
        all_name.set_xalign(0.0);
        all_name.set_hexpand(true);
        all_line.append(&all_name);
        all_row.set_child(Some(&all_line));
        self.packages_list.append(&all_row);
        for package in &rows {
            let row = gtk::ListBoxRow::new();
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let name = gtk::Label::new(Some(&package.name));
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let count = gtk::Label::new(Some(&package.downloads.to_string()));
            count.add_css_class("dim-label");
            count.add_css_class("numeric");
            line.append(&name);
            line.append(&count);
            row.set_child(Some(&line));
            self.packages_list.append(&row);
        }
        // Keep the filter (and its row) when the package still exists; a package
        // that disappeared takes its filter with it instead of hiding everything.
        let selected = match self.package.borrow().clone() {
            Some(id) => rows
                .iter()
                .position(|package| package.package_id == id)
                .map(|index| index as i32 + 1),
            None => Some(0),
        };
        match selected {
            Some(index) => {
                self.packages_list
                    .select_row(self.packages_list.row_at_index(index).as_ref());
            }
            None => {
                *self.package.borrow_mut() = None;
                self.packages_list
                    .select_row(self.packages_list.row_at_index(0).as_ref());
            }
        }
        *self.packages.borrow_mut() = rows;
        self.rebuilding_packages.set(false);
    }

    /// The package behind the selected sidebar row, if the row is a package.
    fn selected_package(&self) -> Option<crate::model::PackageRow> {
        let index = self
            .packages_list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or(-1);
        if index < 1 {
            return None;
        }
        self.packages.borrow().get((index - 1) as usize).cloned()
    }

    /// Ask for a package name and create the package (no id) or rename the given
    /// one with the answer, reloading the section when the daemon answers (Fase 3).
    fn prompt_package_name(
        self: &Rc<Self>,
        title: &str,
        initial: &str,
        package_id: Option<String>,
    ) {
        let dialog = adw::Dialog::builder()
            .title(title)
            .content_width(420)
            .follows_content_size(true)
            .build();
        let header = adw::HeaderBar::new();
        let cancel_button = gtk::Button::with_label(tr(locale(), Msg::Cancel));
        header.pack_start(&cancel_button);
        let save_button = gtk::Button::with_label(tr(locale(), Msg::SaveAction));
        save_button.add_css_class("suggested-action");
        header.pack_end(&save_button);
        let group = adw::PreferencesGroup::new();
        let name_row = adw::EntryRow::builder()
            .title(tr(locale(), Msg::PackageName))
            .text(initial)
            .show_apply_button(false)
            .build();
        group.add(&name_row);
        let page = adw::PreferencesPage::new();
        page.add(&group);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&page));
        dialog.set_child(Some(&toolbar));

        let close_dialog = dialog.clone();
        cancel_button.connect_clicked(move |_| {
            close_dialog.close();
        });
        let enter_save = save_button.clone();
        name_row.connect_entry_activated(move |_| enter_save.emit_clicked());

        let handle = Rc::downgrade(self);
        let save_dialog = dialog.clone();
        save_button.connect_clicked(move |_| {
            let Some(inner) = handle.upgrade() else {
                return;
            };
            let name = name_row.text().trim().to_string();
            save_dialog.close();
            if name.is_empty() {
                return;
            }
            let (method, params) = match &package_id {
                Some(id) => ("package.rename", json!({ "package_id": id, "name": name })),
                None => ("package.create", json!({ "name": name })),
            };
            let bus = crate::client::RequestBus::new();
            bus.spawn(&inner.client, method, params);
            let poll = Rc::downgrade(&inner);
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
                let Some(inner) = poll.upgrade() else {
                    return gtk::glib::ControlFlow::Break;
                };
                if let Some((_, result)) = bus.take().into_iter().next() {
                    match result {
                        Ok(_) => inner.refresh_packages(),
                        Err(err) => inner.toast(&err.ui_message()),
                    }
                    return gtk::glib::ControlFlow::Break;
                }
                gtk::glib::ControlFlow::Continue
            });
        });

        *self.package_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
    }

    /// Run `pause`, `resume`, `cancel` or `delete` on the selected package.
    fn run_package_action(&self, action: &str) {
        let index = self
            .packages_list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or(-1);
        // Row 0 is "all packages": there is no package to act on.
        if index < 1 {
            return;
        }
        let Some(package) = self.packages.borrow().get((index - 1) as usize).cloned() else {
            return;
        };
        let method = format!("package.{action}");
        let mut params = json!({ "package_id": package.package_id });
        if action == "delete" {
            params["delete_file"] = json!(false);
        }
        let bus = crate::client::RequestBus::new();
        bus.spawn(&self.client, &method, params);
    }

    /// Return the caret to the list, so arrows and Enter keep working after a search.
    fn focus_list(&self) {
        self.list_view.grab_focus();
    }

    /// Put the caret in the search entry, so typing filters at once.
    ///
    /// The bar reveals with an animation, and GTK refuses `grab_focus` on a widget that is
    /// not mapped yet, so the first attempt is repeated once the reveal has finished.
    fn focus_search(&self) {
        self.grab_search_focus();
        // The reveal is animated and GTK refuses to focus an unmapped widget, so the
        // request is repeated once the bar has finished appearing.
        let bar = self.search_bar.clone();
        let attempts = std::rc::Rc::clone(&self.focus_attempts);
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
            if let Some(entry) = bar.child().and_downcast::<gtk::SearchEntry>() {
                entry.grab_focus();
                attempts.set(attempts.get() + 1);
            }
        });
    }

    /// Ask the entry for the caret once.
    fn grab_search_focus(&self) {
        if let Some(entry) = self.search_bar.child().and_downcast::<gtk::SearchEntry>() {
            entry.grab_focus();
            self.focus_attempts.set(self.focus_attempts.get() + 1);
        }
    }

    fn build_layout(self: &Rc<Self>) {
        let header = adw::HeaderBar::new();

        let add_button = gtk::Button::with_label(tr(locale(), Msg::AddUrl));
        add_button.add_css_class("suggested-action");
        add_button.set_tooltip_text(Some(tr(locale(), Msg::MenuAddTooltip)));
        header.pack_start(&add_button);
        let add_handle = Rc::downgrade(self);
        add_button.connect_clicked(move |_| {
            if let Some(inner) = add_handle.upgrade() {
                SegmentaWindow(inner).open_add_dialog();
            }
        });

        // The VPN pill sits next to the menu: it is the shortcut to the preference that
        // owns the interface, and it disappears when no interface is configured.
        self.vpn_badge.add_css_class("flat");
        self.vpn_badge.add_css_class("pill");
        self.vpn_badge.set_visible(false);
        let vpn_handle = Rc::downgrade(self);
        self.vpn_badge.connect_clicked(move |_| {
            if let Some(inner) = vpn_handle.upgrade() {
                SegmentaWindow(inner).open_preferences();
            }
        });
        header.pack_end(&self.vpn_badge);

        let search_toggle = self.search_toggle.clone();
        search_toggle.set_icon_name("system-search-symbolic");
        search_toggle.set_tooltip_text(Some("Buscar (Ctrl+F)"));
        header.pack_end(&search_toggle);

        let preferences_button = gtk::Button::new();
        preferences_button.set_icon_name("emblem-system-symbolic");
        preferences_button.set_tooltip_text(Some("Preferencias (Ctrl+,)"));
        header.pack_end(&preferences_button);
        let preferences_handle = Rc::downgrade(self);
        preferences_button.connect_clicked(move |_| {
            if let Some(inner) = preferences_handle.upgrade() {
                SegmentaWindow(inner).open_preferences();
            }
        });

        let menu = gtk::gio::Menu::new();
        menu.append(Some(tr(locale(), Msg::AddUrl)), Some("win.add"));
        menu.append(Some(tr(locale(), Msg::Reload)), Some("win.reload"));
        menu.append(Some(tr(locale(), Msg::Search)), Some("win.search"));
        menu.append(
            Some(tr(locale(), Msg::CleanCompleted)),
            Some("win.clean-completed"),
        );
        menu.append(
            Some(tr(locale(), Msg::MultiSelect)),
            Some("win.multi-select"),
        );
        menu.append(
            Some(tr(locale(), Msg::DeleteSelection)),
            Some("win.delete-selected"),
        );
        menu.append(Some(tr(locale(), Msg::RemotePairing)), Some("win.remote"));
        menu.append(Some(tr(locale(), Msg::RssFeeds)), Some("win.rss"));
        menu.append(Some(tr(locale(), Msg::Statistics)), Some("win.stats"));
        menu.append(
            Some(tr(locale(), Msg::Preferences)),
            Some("win.preferences"),
        );
        menu.append(Some(tr(locale(), Msg::About)), Some("win.about"));
        menu.append(Some(tr(locale(), Msg::Quit)), Some("app.quit"));
        let menu_button = gtk::MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_menu_model(Some(&menu));
        menu_button.set_tooltip_text(Some(tr(locale(), Msg::MenuMain)));
        header.pack_end(&menu_button);

        // Search bar.
        let search_entry = gtk::SearchEntry::new();
        search_entry.set_placeholder_text(Some("Buscar por nombre o URL"));
        self.search_bar.set_child(Some(&search_entry));
        self.search_bar.connect_entry(&search_entry);
        search_toggle
            .bind_property("active", &self.search_bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();
        // The binding alone flips the mode; the caret has to follow, and this is the one
        // path both the mouse click and `win.search` go through.
        let focus_handle = Rc::downgrade(self);
        search_toggle.connect_toggled(move |toggle| {
            let Some(inner) = focus_handle.upgrade() else {
                return;
            };
            if toggle.is_active() {
                inner.focus_search();
            } else {
                inner.focus_list();
            }
        });
        // Escape and the type-ahead belong to the window, not only to the entry.
        self.search_bar.set_key_capture_widget(Some(&self.window));

        let search_handle = Rc::downgrade(self);
        search_entry.connect_search_changed(move |entry| {
            if let Some(inner) = search_handle.upgrade() {
                *inner.query.borrow_mut() = entry.text().to_string();
                inner.refill();
            }
        });

        // Content stack: loading, list, empty and error are distinct pages so
        // "daemon unreachable" never looks like "no downloads".
        self.stack
            .set_transition_type(gtk::StackTransitionType::Crossfade);
        self.stack.add_named(&self.loading_page, Some("loading"));
        self.stack.add_named(&self.build_list_page(), Some("list"));
        self.stack
            .add_named(&self.build_empty_page(), Some("empty"));
        self.stack
            .add_named(&self.build_error_page(), Some("error"));
        self.stack.set_visible_child_name("loading");

        let sidebar = self.build_sidebar();
        let sidebar_page = adw::NavigationPage::builder()
            .title(tr(locale(), Msg::WindowTitle))
            .child(&sidebar)
            .build();

        let content_toolbar = adw::ToolbarView::new();
        content_toolbar.add_top_bar(&header);
        // Directly under the header: GtkSearchBar reveals itself from
        // `search-mode-enabled`, and hiding it with `set_visible(false)` used to keep it
        // out of the layout so the toggle never drew it.
        content_toolbar.add_top_bar(&self.search_bar);
        // The self-update banner lives under the search bar, over the content:
        // revealed only when the daemon offers a version (0.8.1).
        content_toolbar.add_top_bar(&self.update_banner);
        {
            let handle = Rc::downgrade(self);
            self.update_banner.connect_button_clicked(move |_| {
                if let Some(inner) = handle.upgrade() {
                    inner.open_update_dialog();
                }
            });
        }
        content_toolbar.set_content(Some(&self.stack));

        let content_page = adw::NavigationPage::builder()
            .title(tr(locale(), Msg::WindowTitle))
            .child(&content_toolbar)
            .build();

        let split = adw::NavigationSplitView::new();
        split.set_sidebar(Some(&sidebar_page));
        split.set_content(Some(&content_page));
        split.set_min_sidebar_width(210.0);
        split.set_sidebar_width_fraction(0.24);
        split.set_max_sidebar_width(320.0);

        // The navigation view owns the split view so a selected row can push a
        // full detail page with its own header bar and back button.
        let root_page = adw::NavigationPage::builder()
            .title(tr(locale(), Msg::WindowTitle))
            .child(&split)
            .build();
        root_page.set_tag(Some("downloads"));
        self.nav.add(&root_page);
        self.nav.set_vexpand(true);
        self.toast_overlay.set_child(Some(&self.nav));
        self.window.set_content(Some(&self.toast_overlay));

        let close_handle = Rc::downgrade(self);
        self.window.connect_close_request(move |win| {
            if let Some(inner) = close_handle.upgrade() {
                // When the tray is active, closing the window hides it and keeps
                // the process alive (S6). Salir from the tray terminates the process.
                if !close_should_quit(inner.tray_active.get()) {
                    win.set_visible(false);
                    return gtk::glib::Propagation::Stop;
                }
                inner.closed.set(true);
            }
            gtk::glib::Propagation::Proceed
        });
    }

    fn build_sidebar(self: &Rc<Self>) -> gtk::Widget {
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);

        let container = gtk::Box::new(gtk::Orientation::Vertical, 12);
        container.set_margin_top(12);
        container.set_margin_bottom(12);
        container.set_margin_start(12);
        container.set_margin_end(12);

        self.filter_list
            .set_selection_mode(gtk::SelectionMode::Single);
        self.filter_list.add_css_class("navigation-sidebar");
        let mut labels = Vec::new();
        for (index, filter) in Filter::ALL.into_iter().enumerate() {
            let row = gtk::ListBoxRow::new();
            row.set_activatable(true);
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = gtk::Image::from_icon_name(filter.icon_name());
            let label = gtk::Label::new(Some(filter.label(locale())));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            let count = gtk::Label::new(Some("0"));
            count.add_css_class("dim-label");
            count.add_css_class("numeric");
            line.append(&icon);
            line.append(&label);
            line.append(&count);
            row.set_child(Some(&line));
            self.filter_list.append(&row);
            labels.push((filter, count.clone()));
            let _ = index;
        }
        *self.count_labels.borrow_mut() = labels;

        let filter_handle = Rc::downgrade(self);
        self.filter_list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let Some(inner) = filter_handle.upgrade() else {
                return;
            };
            let index = row.index().max(0) as usize;
            if let Some(filter) = Filter::ALL.get(index).copied() {
                inner.set_filter(filter, false);
            }
        });
        self.filter_list
            .select_row(self.filter_list.row_at_index(0).as_ref());

        container.append(&self.filter_list);

        let queue_title = gtk::Label::new(Some(tr(locale(), Msg::Queues)));
        queue_title.set_xalign(0.0);
        queue_title.add_css_class("dim-label");
        queue_title.add_css_class("caption-heading");
        self.queue_list.add_css_class("navigation-sidebar");
        self.queue_list
            .set_selection_mode(gtk::SelectionMode::Single);
        self.queue_group.append(&queue_title);
        self.queue_group.append(&self.queue_list);
        container.append(&self.queue_group);

        let packages_title = gtk::Label::new(Some(tr(locale(), Msg::Packages)));
        packages_title.set_xalign(0.0);
        packages_title.add_css_class("dim-label");
        packages_title.add_css_class("caption-heading");
        self.packages_list.add_css_class("navigation-sidebar");
        self.packages_list
            .set_selection_mode(gtk::SelectionMode::Single);
        container.append(&packages_title);
        container.append(&self.packages_list);

        let packages_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for (label, action) in [
            (tr(locale(), Msg::Pause), "pause"),
            (tr(locale(), Msg::Resume), "resume"),
            (tr(locale(), Msg::Cancel), "cancel"),
            (tr(locale(), Msg::Delete), "delete"),
        ] {
            let button = gtk::Button::with_label(label);
            button.add_css_class("flat");
            button.set_hexpand(true);
            let handle = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(inner) = handle.upgrade() {
                    inner.run_package_action(action);
                }
            });
            packages_actions.append(&button);
        }
        container.append(&packages_actions);

        // Create and rename ask for a name first; the collective actions above act
        // on the selected package directly (Fase 3).
        let packages_edit = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let create_button = gtk::Button::with_label(tr(locale(), Msg::PackageNew));
        create_button.add_css_class("flat");
        create_button.set_hexpand(true);
        let create_handle = Rc::downgrade(self);
        create_button.connect_clicked(move |_| {
            if let Some(inner) = create_handle.upgrade() {
                let title = tr(locale(), Msg::PackageNew).to_string();
                inner.prompt_package_name(&title, "", None);
            }
        });
        packages_edit.append(&create_button);
        let rename_button = gtk::Button::with_label(tr(locale(), Msg::PackageRename));
        rename_button.add_css_class("flat");
        rename_button.set_hexpand(true);
        let rename_handle = Rc::downgrade(self);
        rename_button.connect_clicked(move |_| {
            if let Some(inner) = rename_handle.upgrade() {
                if let Some(package) = inner.selected_package() {
                    let title = tr(locale(), Msg::PackageRename).to_string();
                    inner.prompt_package_name(&title, &package.name, Some(package.package_id));
                }
            }
        });
        packages_edit.append(&rename_button);
        container.append(&packages_edit);

        // Selecting a package filters the download list by it; the first row
        // ("all packages") clears the filter (Fase 3).
        let packages_handle = Rc::downgrade(self);
        self.packages_list.connect_row_selected(move |_, row| {
            let Some(inner) = packages_handle.upgrade() else {
                return;
            };
            if inner.rebuilding_packages.get() {
                return;
            }
            let Some(row) = row else {
                return;
            };
            let index = row.index();
            let filter = if index < 1 {
                None
            } else {
                inner
                    .packages
                    .borrow()
                    .get((index - 1) as usize)
                    .map(|package| package.package_id.clone())
            };
            *inner.package.borrow_mut() = filter;
            inner.refill();
        });

        let queue_handle = Rc::downgrade(self);
        self.queue_list.connect_row_selected(move |_, row| {
            let Some(inner) = queue_handle.upgrade() else {
                return;
            };
            if inner.rebuilding_queues.get() {
                return;
            }
            let name = row.and_then(queue_row_name);
            *inner.queue.borrow_mut() = name;
            inner.refill();
        });

        scrolled.set_child(Some(&container));
        scrolled.upcast()
    }

    fn build_list_page(self: &Rc<Self>) -> gtk::Widget {
        let factory = gtk::SignalListItemFactory::new();
        let bind_handle = Rc::downgrade(self);
        factory.connect_setup(|_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 6);
            list_item.set_child(Some(&placeholder));
            list_item.set_activatable(true);
        });
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(item) = list_item
                .item()
                .and_downcast::<gtk::glib::BoxedAnyObject>()
                .and_then(|boxed| {
                    boxed
                        .try_borrow::<DownloadItem>()
                        .ok()
                        .map(|item| item.clone())
                })
            else {
                return;
            };
            let Some(child) = list_item.child() else {
                return;
            };
            if let Some(inner) = bind_handle.upgrade() {
                inner.fill_row(&child, &item);
            }
        });
        factory.connect_unbind(|_, _object| {
            // Rows keep their widget hierarchy across re-binds so `fill_row` can update in place.
        });

        self.list_view.set_factory(Some(&factory));
        self.list_view.add_css_class("boxed-list");
        // A single click must not imply "activate on pointer contact": with this
        // enabled GTK activated the row as the pointer entered it, which pushed the
        // detail page on hover (0.1.1 bug). Activation is explicit below.
        self.list_view.set_single_click_activate(false);
        let activate_handle = Rc::downgrade(self);
        self.list_view.connect_activate(move |view, position| {
            let Some(inner) = activate_handle.upgrade() else {
                return;
            };
            let task_id = view
                .model()
                .and_then(|model| model.item(position))
                .and_downcast::<gtk::glib::BoxedAnyObject>()
                .and_then(|boxed| {
                    boxed
                        .try_borrow::<DownloadItem>()
                        .ok()
                        .map(|item| item.task_id.clone())
                });
            if let Some(task_id) = task_id {
                inner.open_detail(&task_id);
            }
        });

        let selection_handle = Rc::downgrade(self);
        self.selection.connect_selected_notify(move |selection| {
            let Some(inner) = selection_handle.upgrade() else {
                return;
            };
            let task_id = selection
                .selected_item()
                .and_downcast::<gtk::glib::BoxedAnyObject>()
                .and_then(|boxed| {
                    boxed
                        .try_borrow::<DownloadItem>()
                        .ok()
                        .map(|item| item.task_id.clone())
                });
            // Hover used to select a row, and every selection opened the detail.
            // Selection without keyboard/mouse focus is never a user intent, so it
            // only paints the row; `close_detail` is the sole teardown path.
            if !inner.click_intent.get() && !inner.list_view.has_focus() {
                return;
            }
            // Deselection happens whenever a row is replaced in place, so it
            // must not tear the detail page down; `close_detail` clears it.
            if let Some(task_id) = task_id {
                inner.open_detail(&task_id);
            }
        });

        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        scrolled.set_child(Some(&self.list_view));

        // The truncation notice sits above the list so a capped snapshot never
        // looks like the whole table.
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&self.truncation_label);
        page.append(&scrolled);
        page.upcast()
    }

    fn build_empty_page(self: &Rc<Self>) -> gtk::Widget {
        self.empty_page
            .set_icon_name(Some("folder-download-symbolic"));
        self.empty_page.set_title(tr(locale(), Msg::EmptyTitle));
        self.empty_page.set_description(Some(
            "Añade una URL con el botón «Añadir URL» para empezar.\n\
             El motor de descargas corre en el daemon; si no está activo, \
             inícialo con «systemctl --user start segmenta.socket».",
        ));
        let add_button = gtk::Button::with_label(tr(locale(), Msg::AddUrl));
        add_button.add_css_class("suggested-action");
        add_button.set_halign(gtk::Align::Center);
        let handle = Rc::downgrade(self);
        add_button.connect_clicked(move |_| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).open_add_dialog();
            }
        });
        self.empty_page.set_child(Some(&add_button));
        self.empty_page.clone().upcast()
    }

    fn build_error_page(self: &Rc<Self>) -> gtk::Widget {
        self.error_page
            .set_icon_name(Some("dialog-warning-symbolic"));
        self.error_page.set_title(tr(locale(), Msg::ErrorTitle));
        let content_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content_box.set_halign(gtk::Align::Center);
        let detail = gtk::Label::new(Some(""));
        detail.set_wrap(true);
        detail.set_selectable(true);
        detail.set_justify(gtk::Justification::Center);
        detail.set_max_width_chars(60);
        detail.add_css_class("dim-label");
        self.error_page.set_description(Some(
            "El motor de descargas no responde. Comprueba que el servicio de \
             usuario está activo con «systemctl --user start segmenta.socket».",
        ));
        let retry = gtk::Button::with_label(tr(locale(), Msg::Retry));
        retry.add_css_class("suggested-action");
        retry.set_halign(gtk::Align::Center);
        let handle = Rc::downgrade(self);
        retry.connect_clicked(move |_| {
            if let Some(inner) = handle.upgrade() {
                // Drop the stale connection so the worker connects again before the
                // reload; otherwise the click only repaints the same error.
                inner.retry_connection();
            }
        });
        content_box.append(&detail);
        content_box.append(&retry);
        self.error_page.set_child(Some(&content_box));
        // The page stays hidden until `set_error` switches to it; hiding it here made
        // the stack keep showing the loading spinner forever.
        self.error_page.set_visible(true);
        // Keep a handle on the detail label through the page child chain.
        self.error_page.set_widget_name("segmenta-error-page");
        self.error_page.clone().upcast()
    }

    fn install_actions(self: &Rc<Self>) {
        // The button of the post-update toast: open the folder the browser
        // loads the extension from, so reloading it is one gesture away.
        let folder = gtk::gio::SimpleAction::new("open-extension-folder", None);
        folder.connect_activate(move |_, _| {
            let dir = gtk::glib::user_data_dir().join("segmenta/extensions/chromium");
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        });
        self.window.add_action(&folder);

        let add = gtk::gio::SimpleAction::new("add", None);
        let handle = Rc::downgrade(self);
        add.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).open_add_dialog();
            }
        });
        self.window.add_action(&add);

        let remote = gtk::gio::SimpleAction::new("remote", None);
        let handle = Rc::downgrade(self);
        remote.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).open_remote_dialog();
            }
        });
        self.window.add_action(&remote);

        let rss = gtk::gio::SimpleAction::new("rss", None);
        let handle = Rc::downgrade(self);
        rss.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).open_rss_dialog();
            }
        });
        self.window.add_action(&rss);

        let stats = gtk::gio::SimpleAction::new("stats", None);
        let handle = Rc::downgrade(self);
        rss.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).open_stats_dialog();
            }
        });
        self.window.add_action(&stats);

        let preferences = gtk::gio::SimpleAction::new("preferences", None);
        let handle = Rc::downgrade(self);
        preferences.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).open_preferences();
            }
        });
        self.window.add_action(&preferences);

        let about = gtk::gio::SimpleAction::new("about", None);
        let handle = Rc::downgrade(self);
        about.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).show_about();
            }
        });
        self.window.add_action(&about);

        let reload = gtk::gio::SimpleAction::new("reload", None);
        let handle = Rc::downgrade(self);
        reload.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                inner.set_loading();
                inner.reload_all();
                inner.load_settings();
            }
        });
        self.window.add_action(&reload);

        let search = gtk::gio::SimpleAction::new("search", None);
        let handle = Rc::downgrade(self);
        let search_bar = self.search_bar.clone();
        let search_window = Rc::downgrade(self);
        search.connect_activate(move |_, _| {
            let _ = handle;
            let visible = !search_bar.is_search_mode();
            search_bar.set_search_mode(visible);
            if visible {
                if let Some(inner) = search_window.upgrade() {
                    inner.focus_search();
                }
            }
        });
        self.window.add_action(&search);

        let quit = gtk::gio::SimpleAction::new("quit", None);
        let app = self.app.clone();
        quit.connect_activate(move |_, _| {
            app.quit();
        });
        self.app.add_action(&quit);

        let clean = self.clean_action.clone();
        let handle = Rc::downgrade(self);
        clean.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).begin_clean_completed();
            }
        });
        self.window.add_action(&self.clean_action);

        let delete_selection = self.delete_selection_action.clone();
        let handle = Rc::downgrade(self);
        delete_selection.connect_activate(move |_, _| {
            if let Some(inner) = handle.upgrade() {
                SegmentaWindow(inner).begin_delete_selection();
            }
        });
        self.window.add_action(&self.delete_selection_action);

        let multi_select = self.multi_select_action.clone();
        let handle = Rc::downgrade(self);
        multi_select.connect_activate(move |action, _| {
            let current = action
                .state()
                .and_then(|value| value.get::<bool>())
                .unwrap_or(false);
            if let Some(inner) = handle.upgrade() {
                inner.set_multi_select(!current);
            }
        });
        self.window.add_action(&self.multi_select_action);
    }

    fn install_shortcuts(self: &Rc<Self>) {
        self.app.set_accels_for_action("win.add", &["<Control>n"]);
        self.app
            .set_accels_for_action("win.search", &["<Control>f"]);
        self.app
            .set_accels_for_action("win.preferences", &["<Control>comma"]);
        self.app
            .set_accels_for_action("win.delete-selected", &["<Control>Delete"]);
        self.app.set_accels_for_action("app.quit", &["<Control>q"]);
    }

    fn start_tick(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        gtk::glib::timeout_add_local(TICK, move || {
            let Some(inner) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            inner.tick();
            if inner.closed.get() {
                gtk::glib::ControlFlow::Break
            } else {
                gtk::glib::ControlFlow::Continue
            }
        });
    }

    fn initial_load(self: &Rc<Self>) {
        self.set_loading();
        self.request("system.hello", json!({}), Pending::Hello);
        self.load_settings();
        self.reload_all();
        self.reload_vpn();
        self.refresh_update_status();
        // The sidebar section starts with whatever the daemon already has.
        self.refresh_packages();
    }

    fn request(&self, method: &str, params: Value, pending: Pending) -> u64 {
        let id = self.bus.spawn(&self.client, method, params);
        self.pending.borrow_mut().push((id, pending));
        id
    }

    fn load_settings(&self) {
        self.request("settings.get", json!({}), Pending::Settings);
    }

    fn reload_all(&self) {
        self.request(
            "download.list",
            json!({ "filter": "all", "limit": LIST_LIMIT, "offset": 0 }),
            Pending::Reload,
        );
        // `queue.list` is the only source of queue names: deriving them from the
        // downloads hides empty queues and invents queues the daemon dropped.
        self.request("queue.list", json!({}), Pending::Queues);
    }

    /// Asks for one more page of `download.list` to learn the real size of the
    /// table when the snapshot page came back full.
    fn count_snapshot(&self, offset: usize, pages: usize) {
        self.request(
            "download.list",
            json!({ "filter": "all", "limit": COUNT_PAGE, "offset": offset }),
            Pending::Total { offset, pages },
        );
    }

    fn set_snapshot_total(&self, total: Option<usize>, exact: bool) {
        self.snapshot_total.set(total);
        self.snapshot_total_exact.set(exact);
    }

    /// What the view says about a capped snapshot, with the real table size.
    fn truncation_notice(&self) -> Option<String> {
        let shown = self.store.borrow().len();
        if (shown as u64) < LIST_LIMIT {
            return None;
        }
        // The i18n catalog has no entry for this yet and is out of this unit's
        // surface, so the text is literal and marked as pending localization.
        match self.snapshot_total.get() {
            Some(total) if total <= shown => None,
            Some(total) if self.snapshot_total_exact.get() => Some(format!(
                "Mostrando las primeras {shown} de {total} descargas."
            )),
            Some(total) => Some(format!(
                "Mostrando las primeras {shown} de más de {total} descargas."
            )),
            None => Some(format!(
                "Mostrando las primeras {shown} descargas; hay más."
            )),
        }
    }

    fn refresh_truncation(&self) {
        let notice = self.truncation_notice();
        self.truncation_label
            .set_label(notice.as_deref().unwrap_or_default());
        self.truncation_label.set_visible(notice.is_some());
    }

    /// The queue filter, dropped when the daemon no longer reports that queue.
    fn queue_filter(&self) -> Option<String> {
        let name = self.queue.borrow().clone()?;
        if self.queues.borrow().contains(&name) {
            Some(name)
        } else {
            *self.queue.borrow_mut() = None;
            None
        }
    }

    fn refresh_task(&self, task_id: &str) {
        let mark = self.store.borrow().task_mark(task_id);
        self.request(
            "download.status",
            json!({ "task_id": task_id }),
            Pending::Status {
                task_id: task_id.to_string(),
                mark,
            },
        );
    }

    fn tick(&self) {
        self.pulse_indeterminate();
        while let Some(event) = self.client.poll_event() {
            match event {
                ClientEvent::Connected => {
                    self.connected.set(true);
                    // A reconnect can mean the daemon was restarted by its own
                    // update: re-ask its version (a change relaunches the GUI,
                    // see the Hello answer) and the update state.
                    self.request("system.hello", json!({}), Pending::Hello);
                    self.refresh_update_status();
                    // The worker just connected (possibly after a retry): if the snapshot
                    // is empty or in error, fetch it now instead of staying on the
                    // spinner. This is what a late socket activation needs.
                    let empty = self.store.borrow().is_empty();
                    let failed = matches!(*self.view_state.borrow(), ViewState::Error(_));
                    if empty || failed {
                        self.set_loading();
                        self.reload_all();
                        self.load_settings();
                    }
                }
                ClientEvent::Disconnected(detail) => {
                    self.connected.set(false);
                    self.set_error(format!("No se pudo conectar con el daemon: {detail}"));
                }
                ClientEvent::Notification { method, params } => {
                    self.handle_notification(&method, params);
                }
            }
        }

        let finished = self.bus.take();
        if crate::client::trace_enabled() {
            eprintln!(
                "segmenta-gui: tick finished={} pending={}",
                finished.len(),
                self.pending.borrow().len()
            );
        }
        if finished.is_empty() {
            return;
        }
        let mut pending = std::mem::take(&mut *self.pending.borrow_mut());
        for (id, result) in finished {
            let Some(position) = pending.iter().position(|(entry, _)| *entry == id) else {
                continue;
            };
            let (_, kind) = pending.remove(position);
            self.finish_request(kind, result);
        }
        // `finish_request` may enqueue follow-ups (reload after pause/delete); keep them.
        self.pending.borrow_mut().splice(0..0, pending);
    }

    fn finish_request(&self, kind: Pending, result: Result<Value, ClientError>) {
        if crate::client::trace_enabled() {
            let label = match &kind {
                Pending::Hello => "hello".to_string(),
                Pending::Settings => "settings".to_string(),
                Pending::Reload => "reload".to_string(),
                Pending::Queues => "queues".to_string(),
                Pending::Total { offset, .. } => format!("total from {offset}"),
                Pending::Status { task_id, .. } => format!("status {task_id}"),
                other => format!("{other:?}"),
            };
            match &result {
                Ok(value) => eprintln!(
                    "segmenta-gui: finish {label} ok ({} rows?)",
                    value.as_array().map(Vec::len).unwrap_or(0)
                ),
                Err(err) => eprintln!("segmenta-gui: finish {label} failed: {}", err.ui_message()),
            }
        }
        match kind {
            Pending::Hello => match result {
                Ok(value) => {
                    let version = value
                        .get("daemon_version")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let previous = self.daemon_version.replace(version.clone());
                    if let (Some(previous), Some(version)) = (previous, version) {
                        if previous != version {
                            // The daemon changed version under a running GUI
                            // (it updated itself): come back on the new binary.
                            self.relaunch_after_update();
                        }
                    }
                }
                Err(err) => {
                    // First real diagnosis of a broken connection: surface it.
                    eprintln!("segmenta-gui: system.hello failed: {}", err.ui_message());
                    self.set_error(err.ui_message());
                }
            },
            Pending::Settings => match result {
                Ok(value) => {
                    if let Ok(settings) = serde_json::from_value::<Settings>(value) {
                        *self.settings.borrow_mut() = settings;
                        self.apply_settings_to_ui();
                    }
                }
                Err(err) => self.toast(&err.ui_message()),
            },
            Pending::UpdateStatus => {
                if let Ok(value) = result {
                    self.apply_update_status(value);
                }
            }
            Pending::UpdateAction => match result {
                Ok(value) => self.apply_update_status(value),
                Err(err) => self.toast(&err.ui_message()),
            },
            Pending::Reload => match result {
                Ok(value) => match serde_json::from_value::<Vec<DownloadItem>>(value) {
                    Ok(items) => {
                        *self.last_error.borrow_mut() = None;
                        self.connected.set(true);
                        let returned = items.len();
                        // A full page may hide more rows: the snapshot is capped and
                        // painting its size as the total would be a lie.
                        let capped = returned as u64 >= LIST_LIMIT;
                        self.store.borrow_mut().reload(items);
                        if capped {
                            self.set_snapshot_total(None, false);
                            self.count_snapshot(LIST_LIMIT as usize, 1);
                        } else {
                            self.set_snapshot_total(Some(returned), true);
                        }
                        self.refill();
                        self.update_detail();
                    }
                    Err(err) => self.set_error(
                        tr(locale(), Msg::InvalidListResponse).replace("{error}", &err.to_string()),
                    ),
                },
                Err(err) => self.set_error(err.ui_message()),
            },
            Pending::Queues => match result {
                Ok(value) => {
                    let Some(rows) = value.as_array() else {
                        return;
                    };
                    let names: Vec<String> = rows
                        .iter()
                        .filter_map(|row| row.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect();
                    *self.queues.borrow_mut() = names;
                    // Repaint now: both the sidebar and the queue filter depend on it.
                    self.refill();
                }
                Err(err) => {
                    // A daemon without `queue.list` must not turn the view into an
                    // error page: the snapshot is still usable, only the queue
                    // sidebar stays as it was.
                    if crate::client::trace_enabled() {
                        eprintln!("segmenta-gui: queue.list failed: {}", err.ui_message());
                    }
                }
            },
            Pending::Total { offset, pages } => match result {
                Ok(value) => match serde_json::from_value::<Vec<DownloadItem>>(value) {
                    Ok(items) => {
                        let seen = offset + items.len();
                        let full = items.len() as u64 == COUNT_PAGE;
                        if !full {
                            self.set_snapshot_total(Some(seen), true);
                        } else if pages >= COUNT_PAGES_MAX {
                            // Reporting the bound as exact would be another silent lie.
                            self.set_snapshot_total(Some(seen), false);
                        } else {
                            self.count_snapshot(seen, pages + 1);
                            return;
                        }
                        self.refresh_truncation();
                    }
                    Err(err) => {
                        if crate::client::trace_enabled() {
                            eprintln!("segmenta-gui: download.list count failed: {err}");
                        }
                    }
                },
                Err(err) => {
                    // Without a total the notice says the snapshot has more rows
                    // instead of inventing a number.
                    if crate::client::trace_enabled() {
                        eprintln!(
                            "segmenta-gui: download.list count failed: {}",
                            err.ui_message()
                        );
                    }
                }
            },
            Pending::Status { task_id, mark } => match result {
                Ok(value) => {
                    if let Ok(item) = serde_json::from_value::<DownloadItem>(value) {
                        self.store.borrow_mut().apply_status(item, mark);
                        self.sync_row(&task_id);
                        self.update_detail();
                    }
                }
                Err(err) => self.toast(&err.ui_message()),
            },
            Pending::Pause(task_id)
            | Pending::Resume(task_id)
            | Pending::Cancel(task_id)
            | Pending::Delete(task_id) => match result {
                Ok(_) => {
                    self.store.borrow_mut().remove(&task_id);
                    self.selected.borrow_mut().remove(&task_id);
                    if self
                        .detail
                        .borrow()
                        .as_ref()
                        .map(|detail| detail.task_id == task_id)
                        .unwrap_or(false)
                    {
                        self.close_detail();
                    }
                    self.reload_all();
                }
                Err(err) => self.toast(&err.ui_message()),
            },
            Pending::ExtractPassword(task_id) => match result {
                Ok(_) => {
                    self.close_extract_password_dialog();
                    self.toast(tr(locale(), Msg::ExtractPasswordDone));
                    if self
                        .detail
                        .borrow()
                        .as_ref()
                        .map(|detail| detail.task_id == task_id)
                        .unwrap_or(false)
                    {
                        self.update_detail();
                    }
                    self.reload_all();
                }
                Err(err) => self.fail_extract_password_dialog(&err.ui_message()),
            },
            Pending::Refresh(task_id) => match result {
                Ok(_) => {
                    self.toast(tr(locale(), Msg::RefreshLinkDone));
                    if self
                        .detail
                        .borrow()
                        .as_ref()
                        .map(|detail| detail.task_id == task_id)
                        .unwrap_or(false)
                    {
                        self.update_detail();
                    }
                    self.reload_all();
                }
                Err(err) => self.toast(&err.ui_message()),
            },
            Pending::Keep(task_id) | Pending::Assign(task_id) => match result {
                Ok(_) => {
                    if self
                        .detail
                        .borrow()
                        .as_ref()
                        .map(|detail| detail.task_id == task_id)
                        .unwrap_or(false)
                    {
                        self.update_detail();
                    }
                    self.reload_all();
                }
                Err(err) => self.toast(&err.ui_message()),
            },
            Pending::CleanCompleted => match result {
                Ok(value) => match serde_json::from_value::<CleanCompletedReport>(value) {
                    Ok(report) => {
                        // The answer is known: only now does the dialog go away.
                        self.close_batch_dialog();
                        self.toast(&report.summary(locale()));
                        *self.last_clean_report.borrow_mut() = Some(report);
                        self.reload_all();
                    }
                    Err(err) => self.fail_batch_dialog(
                        &tr(locale(), Msg::InvalidDaemonResponse)
                            .replace("{error}", &err.to_string()),
                    ),
                },
                Err(err) => self.fail_batch_dialog(&err.ui_message()),
            },
            Pending::DeleteMany => match result {
                Ok(value) => match serde_json::from_value::<BatchDeleteReport>(value) {
                    Ok(report) => {
                        // Only the tasks the daemon removed leave the list: a failed
                        // one has to stay visible with its error.
                        let removed: Vec<String> = report
                            .results
                            .iter()
                            .filter(|entry| entry.ok)
                            .map(|entry| entry.task_id.clone())
                            .collect();
                        self.store.borrow_mut().remove_many(&removed);
                        {
                            let mut selected = self.selected.borrow_mut();
                            for task_id in &removed {
                                selected.remove(task_id);
                            }
                        }
                        // Repaint before the reload answers: the removed rows must be
                        // gone as soon as the result is known, not a tick later.
                        self.refill();
                        self.update_detail();
                        self.close_batch_dialog();
                        self.toast(&report.summary(locale()));
                        *self.last_delete_report.borrow_mut() = Some(report);
                        self.reload_all();
                    }
                    Err(err) => self.fail_batch_dialog(
                        &tr(locale(), Msg::InvalidDaemonResponse)
                            .replace("{error}", &err.to_string()),
                    ),
                },
                Err(err) => self.fail_batch_dialog(&err.ui_message()),
            },
        }
    }

    fn handle_notification(&self, method: &str, params: Value) {
        match method {
            "download.event" => self.handle_download_event(params),
            "update.event" => self.refresh_update_status(),
            "system.resync_required" => {
                // The daemon lost events for this client: reload everything.
                self.reload_all();
                if let Some(task_id) = self
                    .detail
                    .borrow()
                    .as_ref()
                    .map(|detail| detail.task_id.clone())
                {
                    self.refresh_task(&task_id);
                }
            }
            _ => {}
        }
    }

    /// Ask the daemon for the update state (0.8.1): the answer paints the
    /// banner, and may fire the post-update extension toast.
    fn refresh_update_status(&self) {
        self.request("update.status", json!({}), Pending::UpdateStatus);
    }

    /// Paint one `update.status` answer: the banner (hidden, progress,
    /// offered or installing) and, once per process and version, the toast
    /// that closes an install whose history says this very version landed.
    fn apply_update_status(&self, status: Value) {
        let locale = locale();
        let phase = status
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let offered = status
            .get("offered")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let latest_version = status
            .pointer("/latest/version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let current_version = status
            .get("current_version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        *self.update_status.borrow_mut() = Some(status.clone());

        let installed_here = status
            .get("history")
            .and_then(Value::as_array)
            .and_then(|history| history.first())
            .map(|entry| {
                entry.get("event").and_then(Value::as_str) == Some("installed")
                    && entry.get("version").and_then(Value::as_str)
                        == Some(current_version.as_str())
            })
            .unwrap_or(false);
        if installed_here
            && self.update_toasted.borrow().as_deref() != Some(current_version.as_str())
        {
            *self.update_toasted.borrow_mut() = Some(current_version.clone());
            let toast = adw::Toast::builder()
                .title(tr(locale, Msg::UpdateExtensionToast).replace("{version}", &current_version))
                .button_label(tr(locale, Msg::UpdateOpenFolder))
                .action_name("win.open-extension-folder")
                .timeout(0)
                .build();
            self.toast_overlay.add_toast(toast);
        }

        if phase == "installing" {
            self.update_banner.set_title(
                &tr(locale, Msg::UpdateInstallingBanner).replace("{version}", &latest_version),
            );
            self.update_banner.set_button_label(None);
            self.update_banner.set_revealed(true);
        } else if offered && matches!(phase.as_str(), "available" | "downloading" | "ready") {
            if phase == "downloading" {
                let downloaded = status
                    .get("downloaded_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let total = status
                    .get("total_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let percent = downloaded
                    .saturating_mul(100)
                    .checked_div(total)
                    .unwrap_or(0);
                self.update_banner.set_title(&format!(
                    "{} {percent}%",
                    tr(locale, Msg::UpdateDownloadingBanner).replace("{version}", &latest_version)
                ));
                self.update_banner.set_button_label(None);
            } else {
                self.update_banner.set_title(
                    &tr(locale, Msg::UpdateAvailableTitle).replace("{version}", &latest_version),
                );
                self.update_banner
                    .set_button_label(Some(tr(locale, Msg::UpdateSeeNews)));
            }
            self.update_banner.set_revealed(true);
        } else {
            self.update_banner.set_revealed(false);
        }
    }

    /// Open the what's-new dialog over the last known status; its buttons run
    /// `update.apply` / `update.postpone` on this window's bus.
    fn open_update_dialog(self: &Rc<Self>) {
        let Some(status) = self.update_status.borrow().clone() else {
            return;
        };
        let handle = Rc::downgrade(self);
        let dialog = crate::update_ui::notes_dialog(
            &status,
            Rc::new(move |action: &str| {
                let Some(inner) = handle.upgrade() else {
                    return;
                };
                match action {
                    "apply" => {
                        inner.request("update.apply", json!({}), Pending::UpdateAction);
                    }
                    "postpone" => {
                        inner.request("update.postpone", json!({}), Pending::UpdateAction);
                    }
                    _ => {}
                }
            }),
        );
        dialog.present(Some(&self.window));
        *self.update_dialog.borrow_mut() = Some(dialog);
    }

    /// The daemon changed version under this GUI: start the new binary once
    /// this process is gone (which also respects the single instance) and
    /// leave, so the window comes back running the new code.
    fn relaunch_after_update(&self) {
        let exe = std::env::current_exe()
            .unwrap_or_else(|_| std::path::PathBuf::from("/usr/bin/segmenta-gui"));
        let pid = std::process::id();
        let script = format!(
            "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; exec \"{}\"",
            exe.display()
        );
        let _ = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        self.app.quit();
    }

    fn handle_download_event(&self, params: Value) {
        let event = match DownloadEvent::parse(params) {
            Some(event) => event,
            None => return,
        };
        match self.store.borrow_mut().observe_seq(event.seq_id) {
            SeqStatus::Duplicate => return,
            SeqStatus::Gap => {
                // Never patch a gap: reload so no row is lost or duplicated.
                self.reload_all();
                return;
            }
            SeqStatus::InOrder => {}
        }

        let Some(task_id) = event.task_id.clone() else {
            return;
        };
        match event.event_type.as_str() {
            "task_progress" => {
                let Some(progress) = event.progress() else {
                    return;
                };
                if self.store.borrow_mut().apply_progress(&task_id, &progress) {
                    self.sync_row(&task_id);
                    self.update_detail();
                } else {
                    // The event overtook the first list answer: reload instead of
                    // dropping the row.
                    self.reload_all();
                }
            }
            "state_changed" => {
                let status = event
                    .data
                    .get("new_state")
                    .and_then(Value::as_str)
                    .map(DownloadStatus::from_wire)
                    .unwrap_or(DownloadStatus::Unknown);
                if self.store.borrow_mut().apply_state(&task_id, status) {
                    self.sync_row(&task_id);
                    self.update_detail();
                    if status == DownloadStatus::Completed {
                        self.notify_completion(&task_id);
                    }
                    self.refresh_task(&task_id);
                } else {
                    self.reload_all();
                }
            }
            "task_completed" => {
                if self
                    .store
                    .borrow_mut()
                    .apply_state(&task_id, DownloadStatus::Completed)
                {
                    self.sync_row(&task_id);
                    self.update_detail();
                }
                self.notify_completion(&task_id);
                self.refresh_task(&task_id);
            }
            "task_failed" => {
                let code = event
                    .data
                    .get("error_code")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let message = event
                    .data
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("error desconocido")
                    .to_string();
                if self
                    .store
                    .borrow_mut()
                    .apply_error(&task_id, code, &message)
                {
                    self.sync_row(&task_id);
                    self.update_detail();
                }
                let filename = self
                    .store
                    .borrow()
                    .get(&task_id)
                    .map(|item| item.filename.clone())
                    .unwrap_or_else(|| task_id.clone());
                self.notify(tr(locale(), Msg::FailedNotification), &filename);
                self.refresh_task(&task_id);
            }
            "task_added" | "download_restarted_due_to_stale_cache" => {
                self.refresh_task(&task_id);
            }
            "segment_started" | "segment_split" | "segment_completed" => {
                let selected = self
                    .detail
                    .borrow()
                    .as_ref()
                    .map(|detail| detail.task_id.clone());
                if selected.as_deref() == Some(task_id.as_str()) {
                    self.refresh_task(&task_id);
                }
            }
            _ => {}
        }
    }

    fn notify_completion(&self, task_id: &str) {
        let filename = self
            .store
            .borrow()
            .get(task_id)
            .map(|item| item.filename.clone())
            .unwrap_or_else(|| task_id.to_string());
        self.notify(tr(locale(), Msg::CompletedNotification), &filename);
    }

    fn notify(&self, title: &str, body: &str) {
        let notification = gtk::gio::Notification::new(title);
        notification.set_body(Some(body));
        notification.set_icon(&gtk::gio::ThemedIcon::new(APP_ID));
        self.app.send_notification(None, &notification);
    }

    fn toast(&self, message: &str) {
        let toast = adw::Toast::new(message);
        toast.set_timeout(4);
        self.toast_overlay.add_toast(toast);
    }

    fn set_loading(&self) {
        if crate::client::trace_enabled() {
            eprintln!("segmenta-gui: view -> Loading");
        }
        *self.view_state.borrow_mut() = ViewState::Loading;
        // A reconnect with data already on screen must not cover the list with the
        // spinner: the loading page only belongs to a cold start or an empty list.
        if !self.store.borrow().is_empty() {
            return;
        }
        // The loading page is detached once the first Ready arrives; put it back for a
        // retry or a reconnect.
        if self.stack.child_by_name("loading").is_none() {
            self.stack.add_named(&self.loading_page, Some("loading"));
        }
        self.stack.set_visible_child_name("loading");
    }

    /// Detach the loading page; a widget that is not in the stack cannot paint.
    fn stop_loading(&self) {
        if crate::client::trace_enabled() {
            eprintln!(
                "segmenta-gui: stop_loading (page attached={})",
                self.stack.child_by_name("loading").is_some()
            );
        }
        // Detach the page from the stack: a hidden widget cannot be painted.
        if let Some(child) = self.stack.child_by_name("loading") {
            self.stack.remove(&child);
        }
    }

    fn set_error(&self, message: String) {
        self.stack.set_visible_child_name("error");
        self.stop_loading();
        if crate::client::trace_enabled() {
            eprintln!("segmenta-gui: view -> Error({message})");
        }
        *self.last_error.borrow_mut() = Some(message.clone());
        *self.view_state.borrow_mut() = ViewState::Error(message.clone());
        let here = locale();
        self.error_page.set_title(tr(here, Msg::ErrorTitle));
        self.error_page.set_description(Some(&format!(
            "{message}\n\n{}\n{}",
            tr(here, Msg::ErrorBody),
            tr(here, Msg::ErrorCommand)
        )));
    }

    /// Retry the connection and reload the view; the error button uses this.
    fn retry_connection(&self) {
        self.client.reconnect();
        self.set_loading();
        self.reload_all();
        self.load_settings();
    }

    fn set_filter(self: &Rc<Self>, filter: Filter, update_selection: bool) {
        self.filter.set(filter);
        if update_selection {
            let index = Filter::ALL
                .iter()
                .position(|candidate| *candidate == filter)
                .unwrap_or(0) as i32;
            if let Some(row) = self.filter_list.row_at_index(index) {
                self.filter_list.select_row(Some(&row));
            }
        }
        self.refill();
    }

    fn index_of(&self, task_id: &str) -> Option<u32> {
        list_items(&self.list_store)
            .iter()
            .position(|item| item.task_id == task_id)
            .map(|index| index as u32)
    }

    /// Rebuilds the visible list from the snapshot.
    /// Dumps the widgets painted at the centre of the window.
    ///
    /// Opt-in with `SEGMENTA_DEBUG_TREE=1`. Types, visibility and mapping only: a QA
    /// capture showed a glyph that no field of this module owns, so the honest way to find
    /// it is to list what is actually painted there.
    fn dump_spinner_tree(&self) {
        if std::env::var_os("SEGMENTA_DEBUG_TREE").is_none() {
            return;
        }
        fn walk(widget: &gtk::Widget, cx: i32, cy: i32, depth: usize, print_children: bool) {
            let alloc = widget.allocation();
            let contains = cx >= alloc.x()
                && cx < alloc.x() + alloc.width()
                && cy >= alloc.y()
                && cy < alloc.y() + alloc.height();
            let name = widget.type_().name();
            let interesting = contains || name.contains("Spinner");
            if interesting {
                let mut chain = Vec::new();
                let mut current = widget.parent();
                while let Some(parent) = current {
                    chain.push(parent.type_().name().to_string());
                    current = parent.parent();
                }
                eprintln!(
                    "segmenta-gui: widget {name} visible={} mapped={} alloc={}x{}+{}+{} depth={depth} parents={chain:?}",
                    widget.is_visible(),
                    widget.is_mapped(),
                    alloc.width(),
                    alloc.height(),
                    alloc.x(),
                    alloc.y()
                );
            }
            let _ = print_children;
            let mut next = widget.first_child();
            while let Some(child) = next {
                walk(&child, cx, cy, depth + 1, false);
                next = child.next_sibling();
            }
        }
        let alloc = self.window.allocation();
        walk(
            self.window.upcast_ref::<gtk::Widget>(),
            alloc.width() / 2,
            alloc.height() / 2,
            0,
            true,
        );
    }

    /// Keeps the bars of tasks with an unknown size visibly moving.
    ///
    /// The tick is the only clock the window has: a bar that pulses once per paint stops
    /// moving between events, which reads as frozen on a stalled stream.
    fn pulse_indeterminate(&self) {
        if let Some(detail) = self.detail.borrow().as_ref() {
            if detail.progress.has_css_class(INDETERMINATE_CLASS) {
                detail.progress.pulse();
            }
        }
        let mut bars = Vec::new();
        collect_indeterminate_bars(self.list_view.upcast_ref::<gtk::Widget>(), &mut bars);
        for bar in bars {
            bar.pulse();
        }
    }

    fn refill(&self) {
        let filter = self.filter.get();
        let query = self.query.borrow().clone();
        let queue = self.queue_filter();
        let package = self.package.borrow().clone();
        let visible: Vec<DownloadItem> = self
            .store
            .borrow()
            .filtered(filter, &query)
            .into_iter()
            .filter(|item| match &queue {
                Some(name) => &item.queue_name == name,
                None => true,
            })
            .filter(|item| match &package {
                Some(id) => item.package_id.as_deref() == Some(id.as_str()),
                None => true,
            })
            .collect();

        let objects: Vec<gtk::glib::BoxedAnyObject> = visible
            .iter()
            .cloned()
            .map(gtk::glib::BoxedAnyObject::new)
            .collect();
        let existing = self.list_store.n_items();
        self.list_store.splice(0, existing, &objects);

        // A refresh keeps the selection of every task the daemon still lists and
        // drops the ones it no longer knows; a checked row can never act on a ghost.
        {
            let store = self.store.borrow();
            self.selected
                .borrow_mut()
                .retain(|task_id| store.get(task_id).is_some());
        }

        let counts = self.store.borrow().counts();
        for (filter, label) in self.count_labels.borrow().iter() {
            label.set_label(&counts.of(*filter).to_string());
        }
        self.refresh_actions();
        self.refresh_queues();
        self.refresh_truncation();

        let state = if !visible.is_empty() {
            ViewState::Ready
        } else if let Some(error) = self.last_error.borrow().clone() {
            ViewState::Error(error)
        } else if self.store.borrow().is_empty() {
            ViewState::Empty
        } else {
            // The snapshot has rows but the current filter hides them.
            ViewState::Empty
        };
        // A package filter that hides everything names the package, not the status
        // filter: the downloads exist, they are just not in this package.
        let title = if package.is_some() && visible.is_empty() && self.last_error.borrow().is_none()
        {
            tr(locale(), Msg::PackageFilterEmpty)
        } else {
            filter.empty_title()
        };
        self.empty_page.set_title(title);
        match state {
            ViewState::Empty => self.stack.set_visible_child_name("empty"),
            ViewState::Ready => self.stack.set_visible_child_name("list"),
            ViewState::Error(_) => self.stack.set_visible_child_name("error"),
            ViewState::Loading => self.stack.set_visible_child_name("loading"),
        }
        if crate::client::trace_enabled() {
            eprintln!(
                "segmenta-gui: refill state={:?} rows={}",
                state,
                self.store.borrow().len()
            );
        }
        // Leaving Loading must stop the spinner *after* the stack switched, otherwise
        // the stopped glyph stays painted behind the list. A list with rows is the
        // strongest evidence there is nothing to load, so the spinner goes away even if
        // the state machine has not caught up: the X11 capture showed it painted over a
        // fully populated list and through the preferences dialog.
        if !matches!(state, ViewState::Loading) || !self.store.borrow().is_empty() {
            self.stop_loading();
        }
        *self.view_state.borrow_mut() = state;
        self.dump_spinner_tree();
    }

    /// Replaces one row in place when it stays visible, else rebuilds.
    fn sync_row(&self, task_id: &str) {
        let Some(item) = self.store.borrow().get(task_id).cloned() else {
            return;
        };
        let filter = self.filter.get();
        let query = self.query.borrow().clone();
        let queue = self.queue_filter();
        let visible = filter.matches(item.status)
            && item.matches(&query)
            && queue
                .as_deref()
                .map(|name| item.queue_name == name)
                .unwrap_or(true);
        match (visible, self.index_of(task_id)) {
            (true, Some(index)) => {
                let selected = self.selected_task_id();
                let object = gtk::glib::BoxedAnyObject::new(item);
                self.list_store.splice(index, 1, &[object]);
                if let Some(selected) = selected {
                    match self.index_of(&selected) {
                        Some(index) => self.selection.set_selected(index),
                        None => self.selection.set_selected(gtk::INVALID_LIST_POSITION),
                    }
                }
                let counts = self.store.borrow().counts();
                for (filter, label) in self.count_labels.borrow().iter() {
                    label.set_label(&counts.of(*filter).to_string());
                }
                if !matches!(*self.view_state.borrow(), ViewState::Ready) {
                    self.refill();
                }
            }
            _ => self.refill(),
        }
        self.refresh_actions();
    }

    fn refresh_queues(&self) {
        // Queue names come from `queue.list`, never from the downloads: an empty
        // queue must stay visible and a dropped one must disappear.
        let names = self.queues.borrow().clone();
        self.queue_group.set_visible(!names.is_empty());

        let current = self.queue.borrow().clone();
        self.rebuilding_queues.set(true);
        while let Some(child) = self.queue_list.first_child() {
            self.queue_list.remove(&child);
        }
        for name in &names {
            let row = gtk::ListBoxRow::new();
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let label = gtk::Label::new(Some(name));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            let count = self
                .store
                .borrow()
                .items()
                .iter()
                .filter(|item| &item.queue_name == name)
                .count();
            let count_label = gtk::Label::new(Some(&count.to_string()));
            count_label.add_css_class("dim-label");
            line.append(&label);
            line.append(&count_label);
            row.set_child(Some(&line));
            self.queue_list.append(&row);
        }
        if let Some(current) = current {
            if let Some(index) = names.iter().position(|name| *name == current) {
                if let Some(row) = self.queue_list.row_at_index(index as i32) {
                    self.queue_list.select_row(Some(&row));
                }
            }
        }
        self.rebuilding_queues.set(false);
    }

    /// Names painted by the queue sidebar, read from the rows themselves so a test
    /// can assert what the user sees instead of what the state claims.
    fn queue_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut child = self.queue_list.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Ok(row) = widget.downcast::<gtk::ListBoxRow>() {
                if let Some(name) = queue_row_name(&row) {
                    names.push(name);
                }
            }
        }
        names
    }

    fn apply_settings_to_ui(&self) {
        // The header has no settings-bound widget yet beyond the add dialog
        // defaults, but preferences must be visible in the next dialog.
    }

    fn open_detail(self: &Rc<Self>, task_id: &str) {
        if let Some(detail) = self.detail.borrow().as_ref() {
            if detail.task_id == task_id {
                self.update_detail();
                return;
            }
        }
        let Some(item) = self.store.borrow().get(task_id).cloned() else {
            return;
        };
        self.close_detail();

        let detail = self.build_detail_page(&item);
        self.nav.push(&detail.page);
        *self.detail.borrow_mut() = Some(detail);
        self.refresh_task(task_id);

        if let Some(detail) = self.detail.borrow().as_ref() {
            update_detail_widgets(detail, &item);
        }
    }

    fn close_detail(&self) {
        if self.detail.borrow_mut().take().is_some() {
            self.selection.set_selected(gtk::INVALID_LIST_POSITION);
            self.nav.pop_to_tag("downloads");
        }
    }

    fn selected_task_id(&self) -> Option<String> {
        self.selection
            .selected_item()
            .and_downcast::<gtk::glib::BoxedAnyObject>()
            .and_then(|boxed| {
                boxed
                    .try_borrow::<DownloadItem>()
                    .ok()
                    .map(|item| item.task_id.clone())
            })
    }

    fn build_detail_page(self: &Rc<Self>, item: &DownloadItem) -> DetailPage {
        let filename = gtk::Label::new(Some(&item.filename));
        filename.set_xalign(0.0);
        filename.set_wrap(true);
        filename.add_css_class("title-2");
        filename.set_selectable(true);

        let path = gtk::Label::new(Some(&item.final_path));
        path.set_xalign(0.0);
        path.set_selectable(true);
        path.set_wrap(true);
        path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        path.add_css_class("dim-label");
        path.set_tooltip_text(Some(&item.final_path));

        let state = gtk::Label::new(Some(item.status.label(locale())));
        state.add_css_class("pill");
        state.set_halign(gtk::Align::Start);

        let progress = gtk::ProgressBar::new();
        progress.set_hexpand(true);
        paint_progress(&progress, item);

        let percent = gtk::Label::new(Some(&progress_label_text(item)));
        percent.add_css_class("numeric");
        percent.add_css_class("dim-label");

        let speed = gtk::Label::new(Some(&format_speed_label(item.speed_bps)));
        let eta = gtk::Label::new(Some(&eta_label(item.eta_seconds)));
        let size = gtk::Label::new(Some(&item.size_line()));
        for label in [&speed, &eta, &size] {
            label.add_css_class("dim-label");
        }

        let meta_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        meta_row.append(&speed);
        meta_row.append(&eta);
        meta_row.append(&size);

        // Package membership (Fase 3): `package.assign` had no control anywhere,
        // and the detail page is where one download is managed.
        let package_ids: Vec<Option<String>> = std::iter::once(None)
            .chain(
                self.packages
                    .borrow()
                    .iter()
                    .map(|package| Some(package.package_id.clone())),
            )
            .collect();
        let package_names: Vec<String> = std::iter::once("Sin paquete".to_string())
            .chain(
                self.packages
                    .borrow()
                    .iter()
                    .map(|package| package.name.clone()),
            )
            .collect();
        let package_model =
            gtk::StringList::new(&package_names.iter().map(String::as_str).collect::<Vec<_>>());
        let package_dropdown = gtk::DropDown::new(Some(package_model), None::<gtk::Expression>);
        let current_package = package_ids
            .iter()
            .position(|id| *id == item.package_id)
            .unwrap_or(0);
        package_dropdown.set_selected(current_package as u32);
        let package_caption = gtk::Label::new(Some(tr(locale(), Msg::PackageSingular)));
        package_caption.add_css_class("dim-label");
        let package_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        package_row.append(&package_caption);
        package_row.append(&package_dropdown);
        package_row.set_visible(package_ids.len() > 1 || item.package_id.is_some());

        let segments = SegmentaSegmentView::default();
        segments.set_size_request(-1, 14);
        segments.set_segments(&item.segments, item.total_bytes.unwrap_or(0));
        let segment_label = gtk::Label::new(Some(&segments.accessible_label()));
        segment_label.set_xalign(0.0);
        segment_label.add_css_class("dim-label");
        segment_label.add_css_class("caption");

        let progress_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        progress_row.append(&progress);
        progress_row.append(&percent);

        let error = gtk::Label::new(item.error_message.as_deref());
        error.set_xalign(0.0);
        error.set_wrap(true);
        error.set_selectable(true);
        error.add_css_class("error");
        error.set_visible(item.error_message.is_some());

        let pause = gtk::Button::with_label("Pausar");
        let resume = gtk::Button::with_label("Reanudar");
        let cancel = gtk::Button::with_label("Cancelar");
        cancel.add_css_class("destructive-action");
        let delete = gtk::Button::with_label("Eliminar");
        delete.add_css_class("destructive-action");
        let keep = gtk::Button::with_label(tr(locale(), Msg::KeepPartial));
        let refresh = gtk::Button::with_label(tr(locale(), Msg::RefreshLink));
        refresh.set_visible(item.status.can_refresh());
        let extract_password = gtk::Button::with_label(tr(locale(), Msg::ExtractPasswordAction));
        extract_password.set_visible(item.password_required);
        let open_folder = gtk::Button::with_label("Abrir carpeta");

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_margin_top(6);
        for button in [
            &pause,
            &resume,
            &cancel,
            &delete,
            &keep,
            &refresh,
            &extract_password,
            &open_folder,
        ] {
            actions.append(button);
        }

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.append(&filename);
        body.append(&path);
        body.append(&state);
        body.append(&progress_row);
        body.append(&meta_row);
        body.append(&package_row);
        body.append(&segments);
        body.append(&segment_label);
        body.append(&error);
        body.append(&actions);

        let clamp = adw::Clamp::new();
        clamp.set_maximum_size(680);
        clamp.set_child(Some(&body));

        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&clamp));

        let page = adw::NavigationPage::builder()
            .title(item.filename.clone())
            .child(&toolbar)
            .build();
        page.set_tag(Some("detail"));

        let detail = DetailPage {
            task_id: item.task_id.clone(),
            page,
            filename,
            path,
            state,
            progress,
            percent,
            speed,
            eta,
            size,
            error,
            segments,
            segment_label,
            pause,
            resume,
            cancel,
            delete,
            keep,
            refresh,
            extract_password,
            open_folder,
            package_dropdown,
            package_ids,
        };

        let handle = Rc::downgrade(self);
        let task_id = item.task_id.clone();
        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.pause.connect_clicked(move |_| {
            if let Some(inner) = button_handle.upgrade() {
                inner.request(
                    "download.pause",
                    json!({ "task_id": button_task }),
                    Pending::Pause(button_task.clone()),
                );
            }
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.resume.connect_clicked(move |_| {
            if let Some(inner) = button_handle.upgrade() {
                inner.request(
                    "download.resume",
                    json!({ "task_id": button_task }),
                    Pending::Resume(button_task.clone()),
                );
            }
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.cancel.connect_clicked(move |_| {
            let Some(inner) = button_handle.upgrade() else {
                return;
            };
            inner.confirm(
                tr(locale(), Msg::ConfirmCancelTitle),
                tr(locale(), Msg::ConfirmCancelBodyLong),
                tr(locale(), Msg::Cancel),
                true,
                Rc::new({
                    let inner = Rc::clone(&inner);
                    let task = button_task.clone();
                    move || {
                        inner.request(
                            "download.cancel",
                            json!({ "task_id": task, "delete_file": false }),
                            Pending::Cancel(task.clone()),
                        );
                    }
                }),
            );
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.delete.connect_clicked(move |_| {
            let Some(inner) = button_handle.upgrade() else {
                return;
            };
            inner.confirm(
                tr(locale(), Msg::ConfirmDeleteTitle),
                tr(locale(), Msg::ConfirmDeleteBodyLong),
                tr(locale(), Msg::Delete),
                true,
                Rc::new({
                    let inner = Rc::clone(&inner);
                    let task = button_task.clone();
                    move || {
                        inner.request(
                            "download.delete",
                            json!({ "task_id": task, "delete_file": false }),
                            Pending::Delete(task.clone()),
                        );
                    }
                }),
            );
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.keep.connect_clicked(move |_| {
            if let Some(inner) = button_handle.upgrade() {
                inner.request(
                    "download.keep",
                    json!({ "task_id": button_task }),
                    Pending::Keep(button_task.clone()),
                );
            }
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.refresh.connect_clicked(move |_| {
            if let Some(inner) = button_handle.upgrade() {
                inner.request(
                    "download.refresh",
                    json!({ "task_id": button_task }),
                    Pending::Refresh(button_task.clone()),
                );
            }
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.extract_password.connect_clicked(move |_| {
            if let Some(inner) = button_handle.upgrade() {
                inner.present_extract_password_dialog(&button_task);
            }
        });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        let assign_ids = detail.package_ids.clone();
        detail
            .package_dropdown
            .connect_selected_notify(move |dropdown| {
                let Some(inner) = button_handle.upgrade() else {
                    return;
                };
                let Some(Some(package_id)) = assign_ids.get(dropdown.selected() as usize) else {
                    return;
                };
                // The periodic refresh also moves the dropdown; only a real change
                // by the user is a request.
                let current = inner
                    .store
                    .borrow()
                    .get(&button_task)
                    .and_then(|item| item.package_id.clone());
                if current.as_deref() == Some(package_id.as_str()) {
                    return;
                }
                inner.request(
                    "package.assign",
                    json!({ "package_id": package_id, "task_id": button_task }),
                    Pending::Assign(button_task.clone()),
                );
            });

        let button_handle = handle.clone();
        let button_task = task_id.clone();
        detail.open_folder.connect_clicked(move |_| {
            let Some(inner) = button_handle.upgrade() else {
                return;
            };
            let path = inner
                .store
                .borrow()
                .get(&button_task)
                .map(|item| item.final_path.clone())
                .unwrap_or_default();
            open_folder_of(&inner.window, &path);
        });

        detail
    }

    fn update_detail(&self) {
        let task_id = match self.detail.borrow().as_ref() {
            Some(detail) => detail.task_id.clone(),
            None => return,
        };
        let Some(item) = self.store.borrow().get(&task_id).cloned() else {
            self.close_detail();
            return;
        };
        if let Some(detail) = self.detail.borrow().as_ref() {
            update_detail_widgets(detail, &item);
        }
    }

    fn confirm(
        self: &Rc<Self>,
        heading: &str,
        body: &str,
        accept: &str,
        destructive: bool,
        on_accept: Rc<dyn Fn()>,
    ) {
        let alert = adw::AlertDialog::new(Some(heading), Some(body));
        alert.add_response("cancel", "Volver");
        alert.add_response("accept", accept);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        if destructive {
            alert.set_response_appearance("accept", adw::ResponseAppearance::Destructive);
        }
        let window = self.window.clone();
        *self.confirm_dialog.borrow_mut() = Some(alert.clone());
        let pending = Rc::downgrade(self);
        alert.choose(
            Some(&window),
            None::<&gtk::gio::Cancellable>,
            move |response| {
                if let Some(inner) = pending.upgrade() {
                    *inner.confirm_dialog.borrow_mut() = None;
                }
                if response == "accept" {
                    on_accept();
                }
            },
        );
    }

    /// Ask for confirmation before deleting the selected task (the detail button path).
    fn begin_delete_selected(self: &Rc<Self>) {
        let Some(item) = SegmentaWindow(Rc::clone(self)).detail() else {
            return;
        };
        let task = item.task_id.clone();
        let handle = Rc::downgrade(self);
        self.confirm(
            tr(locale(), Msg::ConfirmDeleteTitle),
            tr(locale(), Msg::ConfirmDeleteBodyLong),
            tr(locale(), Msg::Delete),
            true,
            Rc::new(move || {
                if let Some(inner) = handle.upgrade() {
                    inner.request(
                        "download.delete",
                        json!({ "task_id": task, "delete_file": false }),
                        Pending::Delete(task.clone()),
                    );
                }
            }),
        );
    }
    fn fill_row(self: &Rc<Self>, widget: &gtk::Widget, item: &DownloadItem) {
        let Some(row) = widget.downcast_ref::<gtk::Box>() else {
            return;
        };
        let is_multi = self.multi_select.get();
        let badge = item.media_badge();
        let meta_text = if badge.is_empty() {
            item.progress_line()
        } else {
            format!("{badge} · {}", item.progress_line())
        };

        if let Some(widgets) = extract_row_widgets(row, is_multi) {
            if let Some(check) = &widgets.check {
                check.set_active(self.selected.borrow().contains(&item.task_id));
            }
            widgets.title.set_label(&item.filename);
            widgets.title.set_tooltip_text(Some(&item.filename));
            widgets.status.set_label(item.status.label(locale()));
            paint_progress(&widgets.bar, item);
            widgets
                .bar
                .update_property(&[gtk::accessible::Property::Label(&format!(
                    "Progreso de {}: {}",
                    item.filename,
                    progress_label_text(item)
                ))]);
            widgets.meta.set_label(&meta_text);

            let is_scheduled =
                item.status == DownloadStatus::Pending && item.scheduled_at.is_some();
            if item.speed_bps > 0 && !is_scheduled {
                widgets
                    .speed
                    .set_label(&crate::model::format_speed(item.speed_bps));
                widgets.speed.set_visible(true);
            } else {
                widgets.speed.set_label("");
                widgets.speed.set_visible(false);
            }
            return;
        }

        while let Some(child) = row.first_child() {
            row.remove(&child);
        }
        row.set_orientation(gtk::Orientation::Horizontal);
        row.set_spacing(10);
        row.set_margin_top(10);
        row.set_margin_bottom(10);
        row.set_margin_start(12);
        row.set_margin_end(12);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.set_hexpand(true);

        let title = gtk::Label::new(Some(&item.filename));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        title.set_tooltip_text(Some(&item.filename));
        title.add_css_class("heading");

        let status = gtk::Label::new(Some(item.status.label(locale())));
        status.set_xalign(0.0);
        status.add_css_class("caption");
        status.add_css_class("dim-label");

        let bar = gtk::ProgressBar::new();
        paint_progress(&bar, item);
        bar.update_property(&[gtk::accessible::Property::Label(&format!(
            "Progreso de {}: {}",
            item.filename,
            progress_label_text(item)
        ))]);

        let meta = gtk::Label::new(Some(&meta_text));
        meta.set_xalign(0.0);
        meta.set_ellipsize(gtk::pango::EllipsizeMode::End);
        meta.add_css_class("caption");
        meta.add_css_class("dim-label");

        body.append(&title);
        body.append(&status);
        body.append(&bar);
        body.append(&meta);

        let speed = gtk::Label::new(None);
        speed.add_css_class("caption");
        speed.add_css_class("dim-label");
        speed.add_css_class("numeric");
        speed.add_css_class("speed-label");
        speed.set_valign(gtk::Align::Center);
        speed.set_halign(gtk::Align::End);
        speed.set_tooltip_text(Some(tr(locale(), Msg::Speed)));
        speed.update_property(&[gtk::accessible::Property::Label(tr(locale(), Msg::Speed))]);

        let is_scheduled = item.status == DownloadStatus::Pending && item.scheduled_at.is_some();
        if item.speed_bps > 0 && !is_scheduled {
            speed.set_label(&crate::model::format_speed(item.speed_bps));
            speed.set_visible(true);
        } else {
            speed.set_label("");
            speed.set_visible(false);
        }

        if is_multi {
            let check = gtk::CheckButton::new();
            check.set_active(self.selected.borrow().contains(&item.task_id));
            check.set_valign(gtk::Align::Center);
            check.set_tooltip_text(Some(tr(locale(), Msg::MultiSelectHint)));
            check.update_property(&[gtk::accessible::Property::Label(&format!(
                "{}: {}",
                tr(locale(), Msg::MultiSelectHint),
                item.filename
            ))]);
            let handle = Rc::downgrade(self);
            let task_id = item.task_id.clone();
            check.connect_toggled(move |check| {
                if let Some(inner) = handle.upgrade() {
                    inner.set_task_selected(&task_id, check.is_active());
                }
            });
            row.append(&check);
        }

        row.append(&body);
        row.append(&speed);
    }

    fn set_multi_select(self: &Rc<Self>, enabled: bool) {
        self.multi_select.set(enabled);
        self.multi_select_action
            .set_state(&gtk::glib::Variant::from(enabled));
        // Repaint so the checkbox column appears or disappears; the selection is kept
        // by task id, so toggling the mode never loses it.
        self.refill();
    }

    fn set_task_selected(&self, task_id: &str, selected: bool) -> bool {
        if self.store.borrow().get(task_id).is_none() {
            return false;
        }
        {
            let mut ids = self.selected.borrow_mut();
            if selected {
                ids.insert(task_id.to_string());
            } else {
                ids.remove(task_id);
            }
        }
        self.refresh_actions();
        true
    }

    /// Checked ids in the order the list paints them.
    fn selected_task_ids(&self) -> Vec<String> {
        let selected = self.selected.borrow();
        self.store
            .borrow()
            .items()
            .iter()
            .filter(|item| selected.contains(&item.task_id))
            .map(|item| item.task_id.clone())
            .collect()
    }

    /// Gates the destructive actions on real state: a completed row exists, a task is
    /// checked. A disabled menu entry is a documented state, never a silent no-op.
    fn refresh_actions(&self) {
        let completed = self.store.borrow().counts().completed;
        self.clean_action.set_enabled(completed > 0);
        let has_selection = !self.selected.borrow().is_empty();
        self.delete_selection_action.set_enabled(has_selection);
    }

    /// "Limpiar completadas": only `completed` rows, never a file.
    fn begin_clean_completed(self: &Rc<Self>) {
        let count = self.store.borrow().counts().completed;
        if count == 0 {
            self.toast(tr(locale(), Msg::CleanCompletedNone));
            return;
        }
        let body = tr(locale(), Msg::CleanCompletedBody).replace("{count}", &count.to_string());
        self.present_batch_dialog(
            tr(locale(), Msg::CleanCompletedTitle),
            body,
            tr(locale(), Msg::CleanCompleted),
            None,
            BatchKind::CleanCompleted { count },
        );
    }

    /// "Eliminar" over the checked tasks, with the file checkbox off by default.
    fn begin_delete_selection(self: &Rc<Self>) {
        let task_ids = self.selected_task_ids();
        if task_ids.is_empty() {
            self.toast(tr(locale(), Msg::DeleteSelectionNone));
            return;
        }
        let summary = self.store.borrow().selection_summary(&task_ids);
        self.present_batch_dialog(
            tr(locale(), Msg::DeleteSelectionTitle),
            summary.body(locale()),
            tr(locale(), Msg::Delete),
            Some((
                tr(locale(), Msg::DeleteFilesCheckbox),
                tr(locale(), Msg::DeleteFilesCheckboxHint),
            )),
            BatchKind::DeleteSelection { task_ids, summary },
        );
    }

    /// Open the extraction-password dialog for one waiting task.
    fn present_extract_password_dialog(self: &Rc<Self>, task_id: &str) {
        self.close_extract_password_dialog();
        let heading = tr(locale(), Msg::ExtractPasswordTitle);
        let dialog = adw::Dialog::builder()
            .title(heading)
            .content_width(460)
            .follows_content_size(true)
            .build();

        let header = adw::HeaderBar::new();
        let cancel = gtk::Button::with_label(tr(locale(), Msg::Cancel));
        header.pack_start(&cancel);
        let accept = gtk::Button::with_label(tr(locale(), Msg::ExtractPasswordAccept));
        accept.add_css_class("suggested-action");
        header.pack_end(&accept);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(12);
        content.set_margin_bottom(18);
        content.set_margin_start(18);
        content.set_margin_end(18);

        let title = gtk::Label::new(Some(heading));
        title.set_xalign(0.0);
        title.set_wrap(true);
        title.add_css_class("title-4");
        let body_label = gtk::Label::new(Some(tr(locale(), Msg::ExtractPasswordBody)));
        body_label.set_xalign(0.0);
        body_label.set_wrap(true);
        content.append(&title);
        content.append(&body_label);

        // Hidden field, like the site-login password entry in Preferences.
        let entry = gtk::PasswordEntry::builder()
            .placeholder_text(tr(locale(), Msg::ExtractPasswordField))
            .show_peek_icon(true)
            .build();
        content.append(&entry);

        let error = gtk::Label::new(None);
        error.set_xalign(0.0);
        error.set_wrap(true);
        error.set_selectable(true);
        error.add_css_class("error");
        error.set_visible(false);
        content.append(&error);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        dialog.set_child(Some(&toolbar));

        let handle = Rc::downgrade(self);
        cancel.connect_clicked(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.dismiss_extract_password_dialog();
            }
        });
        let handle = Rc::downgrade(self);
        accept.connect_clicked(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.accept_extract_password_dialog();
            }
        });
        let handle = Rc::downgrade(self);
        entry.connect_activate(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.accept_extract_password_dialog();
            }
        });
        let handle = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.extract_password_dialog.borrow_mut().take();
            }
        });

        *self.extract_password_dialog.borrow_mut() = Some(ExtractPasswordDialog {
            dialog: dialog.clone(),
            entry,
            error,
            accept,
            cancel,
            task_id: task_id.to_string(),
            waiting: Cell::new(false),
        });
        dialog.present(Some(&self.window));
    }

    /// Send the typed password to the daemon (`download.extract_password`).
    fn accept_extract_password_dialog(self: &Rc<Self>) -> bool {
        let (task_id, password) = {
            let open = self.extract_password_dialog.borrow();
            let Some(dialog) = open.as_ref() else {
                return false;
            };
            if dialog.waiting.get() {
                return false;
            }
            (dialog.task_id.clone(), dialog.entry.text().to_string())
        };
        if password.is_empty() {
            return false;
        }
        if let Some(dialog) = self.extract_password_dialog.borrow().as_ref() {
            dialog.waiting.set(true);
            dialog.dialog.set_can_close(false);
            dialog.accept.set_sensitive(false);
            dialog.cancel.set_sensitive(false);
            dialog.entry.set_sensitive(false);
            dialog
                .accept
                .set_label(tr(locale(), Msg::ExtractPasswordExtracting));
        }
        self.request(
            "download.extract_password",
            json!({ "task_id": task_id, "password": password }),
            Pending::ExtractPassword(task_id.clone()),
        );
        true
    }

    fn dismiss_extract_password_dialog(&self) {
        let taken = self.extract_password_dialog.borrow_mut().take();
        let Some(dialog) = taken else {
            return;
        };
        if dialog.waiting.get() {
            *self.extract_password_dialog.borrow_mut() = Some(dialog);
            return;
        }
        dialog.dialog.close();
    }

    fn close_extract_password_dialog(&self) {
        let taken = self.extract_password_dialog.borrow_mut().take();
        let Some(dialog) = taken else {
            return;
        };
        dialog.waiting.set(false);
        dialog.dialog.set_can_close(true);
        dialog.accept.set_sensitive(true);
        dialog.dialog.close();
    }

    /// Keep the dialog open on a daemon error so it is readable and retryable.
    fn fail_extract_password_dialog(&self, message: &str) {
        if let Some(dialog) = self.extract_password_dialog.borrow().as_ref() {
            dialog.error.set_label(message);
            dialog.error.set_visible(true);
            dialog.waiting.set(false);
            dialog.dialog.set_can_close(true);
            dialog.accept.set_sensitive(true);
            dialog.cancel.set_sensitive(true);
            dialog.entry.set_sensitive(true);
            dialog
                .accept
                .set_label(tr(locale(), Msg::ExtractPasswordAccept));
        }
        self.toast(message);
    }

    fn present_batch_dialog(
        self: &Rc<Self>,
        heading: &str,
        body: String,
        accept_label: &str,
        checkbox: Option<(&str, &str)>,
        kind: BatchKind,
    ) {
        self.close_batch_dialog();
        let dialog = adw::Dialog::builder()
            .title(heading)
            .content_width(460)
            .follows_content_size(true)
            .build();

        let header = adw::HeaderBar::new();
        let cancel = gtk::Button::with_label(tr(locale(), Msg::Cancel));
        header.pack_start(&cancel);
        let accept = gtk::Button::with_label(accept_label);
        accept.add_css_class("destructive-action");
        header.pack_end(&accept);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(12);
        content.set_margin_bottom(18);
        content.set_margin_start(18);
        content.set_margin_end(18);

        let title = gtk::Label::new(Some(heading));
        title.set_xalign(0.0);
        title.set_wrap(true);
        title.add_css_class("title-4");
        let body_label = gtk::Label::new(Some(&body));
        body_label.set_xalign(0.0);
        body_label.set_wrap(true);
        content.append(&title);
        content.append(&body_label);

        let delete_files = checkbox.map(|(label, hint)| {
            let check = gtk::CheckButton::with_label(label);
            // Destructive by nature: it always starts unchecked.
            check.set_active(false);
            check.set_tooltip_text(Some(hint));
            content.append(&check);
            let hint_label = gtk::Label::new(Some(hint));
            hint_label.set_xalign(0.0);
            hint_label.set_wrap(true);
            hint_label.add_css_class("caption");
            hint_label.add_css_class("dim-label");
            content.append(&hint_label);
            check
        });

        let error = gtk::Label::new(None);
        error.set_xalign(0.0);
        error.set_wrap(true);
        error.set_selectable(true);
        error.add_css_class("error");
        error.set_visible(false);
        content.append(&error);

        // Keyboard: Enter is the safe answer, so it never confirms a destructive
        // action; Escape closes the dialog through AdwDialog itself.
        let keys = gtk::EventControllerKey::new();
        let key_handle = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, keyval, _, _| {
            if matches!(keyval, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter) {
                if let Some(inner) = key_handle.upgrade() {
                    inner.dismiss_batch_dialog();
                }
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        content.add_controller(keys);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        dialog.set_child(Some(&toolbar));

        let handle = Rc::downgrade(self);
        cancel.connect_clicked(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.dismiss_batch_dialog();
            }
        });
        let handle = Rc::downgrade(self);
        accept.connect_clicked(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.accept_batch_dialog();
            }
        });
        let handle = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(inner) = handle.upgrade() {
                inner.batch_dialog.borrow_mut().take();
            }
        });

        let checkbox_label = checkbox.map(|(label, _)| label.to_string());
        *self.batch_dialog.borrow_mut() = Some(BatchDialog {
            dialog: dialog.clone(),
            body: body_label,
            error,
            accept,
            cancel,
            delete_files,
            checkbox_label,
            kind,
            accept_label: accept_label.to_string(),
            waiting: Cell::new(false),
        });
        dialog.present(Some(&self.window));
    }

    /// Answers the open batch dialog with its accept action.
    fn accept_batch_dialog(self: &Rc<Self>) -> bool {
        let (kind, delete_files) = {
            let open = self.batch_dialog.borrow();
            let Some(dialog) = open.as_ref() else {
                return false;
            };
            if dialog.waiting.get() {
                return false;
            }
            let delete_files = dialog
                .delete_files
                .as_ref()
                .is_some_and(|check| check.is_active());
            (dialog.kind.clone(), delete_files)
        };
        if let Some(dialog) = self.batch_dialog.borrow().as_ref() {
            dialog.waiting.set(true);
            // Escape must not hide a destructive request whose outcome is unknown.
            dialog.dialog.set_can_close(false);
            dialog.accept.set_sensitive(false);
            dialog.cancel.set_sensitive(false);
            if let Some(check) = dialog.delete_files.as_ref() {
                check.set_sensitive(false);
            }
            dialog.accept.set_label(match &dialog.kind {
                BatchKind::CleanCompleted { .. } => tr(locale(), Msg::Cleaning),
                BatchKind::DeleteSelection { .. } => tr(locale(), Msg::Deleting),
            });
        }
        match kind {
            BatchKind::CleanCompleted { .. } => {
                self.request(
                    "download.clean_completed",
                    json!({}),
                    Pending::CleanCompleted,
                );
            }
            BatchKind::DeleteSelection { task_ids, .. } => {
                self.request(
                    "download.delete_many",
                    json!({ "task_ids": task_ids, "delete_files": delete_files }),
                    Pending::DeleteMany,
                );
            }
        }
        true
    }

    /// Closes the dialog as the safe answer (nothing is sent).
    fn dismiss_batch_dialog(&self) {
        // The borrow is scoped: `close()` re-enters the `closed` handler, which takes
        // the same cell, and holding the `RefMut` across it aborts the process.
        let taken = self.batch_dialog.borrow_mut().take();
        let Some(dialog) = taken else {
            return;
        };
        if dialog.waiting.get() {
            // A destructive request is in flight: hiding the dialog would hide an
            // outcome nobody knows yet.
            *self.batch_dialog.borrow_mut() = Some(dialog);
            return;
        }
        dialog.dialog.close();
    }

    fn close_batch_dialog(&self) {
        let taken = self.batch_dialog.borrow_mut().take();
        let Some(dialog) = taken else {
            return;
        };
        // `can_close(false)` also blocks the programmatic close: without restoring it the
        // dialog stays on screen with its button frozen once the answer arrives, which is
        // exactly what the Ubuntu QA saw with "Limpiando…" disabled forever.
        dialog.waiting.set(false);
        dialog.dialog.set_can_close(true);
        dialog.accept.set_sensitive(true);
        dialog.dialog.close();
    }

    /// Keeps the dialog open on a failure so the error is readable and retryable.
    fn fail_batch_dialog(&self, message: &str) {
        if let Some(dialog) = self.batch_dialog.borrow().as_ref() {
            dialog.error.set_label(message);
            dialog.error.set_visible(true);
            dialog.waiting.set(false);
            dialog.dialog.set_can_close(true);
            dialog.accept.set_sensitive(true);
            dialog.cancel.set_sensitive(true);
            dialog.accept.set_label(&dialog.accept_label);
            if let Some(check) = dialog.delete_files.as_ref() {
                check.set_sensitive(true);
            }
        }
        self.toast(message);
    }
}

struct RowWidgets {
    check: Option<gtk::CheckButton>,
    title: gtk::Label,
    status: gtk::Label,
    bar: gtk::ProgressBar,
    meta: gtk::Label,
    speed: gtk::Label,
}

fn extract_row_widgets(row: &gtk::Box, multi_select: bool) -> Option<RowWidgets> {
    if multi_select {
        let check = row.first_child()?.downcast::<gtk::CheckButton>().ok()?;
        let body = check.next_sibling()?.downcast::<gtk::Box>().ok()?;
        let speed = body.next_sibling()?.downcast::<gtk::Label>().ok()?;
        if !speed.has_css_class("speed-label") {
            return None;
        }
        let title = body.first_child()?.downcast::<gtk::Label>().ok()?;
        let status = title.next_sibling()?.downcast::<gtk::Label>().ok()?;
        let bar = status.next_sibling()?.downcast::<gtk::ProgressBar>().ok()?;
        let meta = bar.next_sibling()?.downcast::<gtk::Label>().ok()?;
        Some(RowWidgets {
            check: Some(check),
            title,
            status,
            bar,
            meta,
            speed,
        })
    } else {
        let body = row.first_child()?.downcast::<gtk::Box>().ok()?;
        let speed = body.next_sibling()?.downcast::<gtk::Label>().ok()?;
        if !speed.has_css_class("speed-label") {
            return None;
        }
        let title = body.first_child()?.downcast::<gtk::Label>().ok()?;
        let status = title.next_sibling()?.downcast::<gtk::Label>().ok()?;
        let bar = status.next_sibling()?.downcast::<gtk::ProgressBar>().ok()?;
        let meta = bar.next_sibling()?.downcast::<gtk::Label>().ok()?;
        Some(RowWidgets {
            check: None,
            title,
            status,
            bar,
            meta,
            speed,
        })
    }
}

/// Queue name painted by one sidebar row: the first label of its box.
fn queue_row_name(row: &gtk::ListBoxRow) -> Option<String> {
    row.child()
        .and_then(|child| child.downcast::<gtk::Box>().ok())
        .and_then(|line| line.first_child())
        .and_then(|label| label.downcast::<gtk::Label>().ok())
        .map(|label| label.label().to_string())
}

fn format_speed_label(speed: u64) -> String {
    crate::model::format_speed(speed)
}

/// Paints one download on a progress bar.
///
/// A known size gets its real fraction. An unknown one (`total_bytes: null`, which is
/// what the HLS/DASH stream path publishes, or `0`, which is what a torrent reports
/// before the metadata arrives) gets activity mode plus the bytes that did arrive:
/// a fraction computed from an unknown total is 0 for the whole transfer, and that is
/// the bar the user saw frozen until completion.
fn paint_progress(bar: &gtk::ProgressBar, item: &DownloadItem) {
    if item.has_known_total() {
        bar.remove_css_class(INDETERMINATE_CLASS);
        bar.set_show_text(false);
        bar.set_text(None);
        bar.set_fraction(item.progress());
    } else {
        bar.add_css_class(INDETERMINATE_CLASS);
        bar.set_fraction(0.0);
        bar.set_show_text(true);
        bar.set_text(Some(&progress_label_text(item)));
        // Activity mode: every call moves the block one `pulse_step`. The window tick
        // keeps it moving even when the daemon has no new bytes to report.
        bar.pulse();
    }
}

/// `42 %` when the total is known, the downloaded bytes while it is not.
fn progress_label_text(item: &DownloadItem) -> String {
    if item.has_known_total() {
        format!("{:.0} %", item.progress() * 100.0)
    } else {
        crate::model::format_bytes(item.downloaded_bytes)
    }
}

fn eta_label(seconds: Option<u64>) -> String {
    crate::model::format_eta(seconds)
}

fn update_detail_widgets(detail: &DetailPage, item: &DownloadItem) {
    detail.filename.set_label(&item.filename);
    detail.path.set_label(&item.final_path);
    detail.path.set_tooltip_text(Some(&item.final_path));
    detail.state.set_label(item.status.label(locale()));
    paint_progress(&detail.progress, item);
    let percent = progress_label_text(item);
    detail.percent.set_label(&percent);
    detail
        .progress
        .update_property(&[gtk::accessible::Property::Label(&format!(
            "Progreso: {percent}"
        ))]);
    detail.speed.set_label(&format_speed_label(item.speed_bps));
    detail.eta.set_label(&eta_label(item.eta_seconds));
    detail.size.set_label(&item.size_line());
    detail
        .error
        .set_label(item.error_message.as_deref().unwrap_or(""));
    detail.error.set_visible(item.error_message.is_some());
    detail
        .segments
        .set_segments(&item.segments, item.total_bytes.unwrap_or(0));
    detail
        .segment_label
        .set_label(&detail.segments.accessible_label());
    detail.pause.set_visible(item.status.can_pause());
    detail.resume.set_visible(item.status.can_resume());
    detail.cancel.set_visible(item.status.can_cancel());
    detail.delete.set_visible(item.status.can_delete());
    detail.keep.set_visible(item.status.can_keep());
    detail.refresh.set_visible(item.status.can_refresh());
    detail.extract_password.set_visible(item.password_required);
    detail.open_folder.set_visible(!item.final_path.is_empty());
    if let Some(position) = detail
        .package_ids
        .iter()
        .position(|id| *id == item.package_id)
    {
        detail.package_dropdown.set_selected(position as u32);
    }
}

/// CSS marker of a progress bar whose real size the daemon does not know yet: HLS/DASH
/// streams, torrents before metadata and media tasks before yt-dlp prints a total.
const INDETERMINATE_CLASS: &str = "indeterminate";

/// Collects the bars painting an unknown size, so the tick can keep them pulsing.
fn collect_indeterminate_bars(widget: &gtk::Widget, bars: &mut Vec<gtk::ProgressBar>) {
    if let Some(bar) = widget.downcast_ref::<gtk::ProgressBar>() {
        if bar.has_css_class(INDETERMINATE_CLASS) {
            bars.push(bar.clone());
        }
        return;
    }
    let mut next = widget.first_child();
    while let Some(child) = next {
        next = child.next_sibling();
        collect_indeterminate_bars(&child, bars);
    }
}

/// Fractions of every progress bar under `widget`, in paint order.
fn collect_progress_bars(widget: &gtk::Widget, fractions: &mut Vec<f64>) {
    if let Some(bar) = widget.downcast_ref::<gtk::ProgressBar>() {
        fractions.push(bar.fraction());
        return;
    }
    let mut next = widget.first_child();
    while let Some(child) = next {
        next = child.next_sibling();
        collect_progress_bars(&child, fractions);
    }
}

/// Dedicated speed labels under `widget`, in paint order.
fn collect_speed_labels(widget: &gtk::Widget, speeds: &mut Vec<String>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        if label.has_css_class("speed-label") {
            if label.is_visible() {
                speeds.push(label.label().to_string());
            } else {
                speeds.push(String::new());
            }
            return;
        }
    }
    let mut next = widget.first_child();
    while let Some(child) = next {
        next = child.next_sibling();
        collect_speed_labels(&child, speeds);
    }
}

fn list_items(store: &gtk::gio::ListStore) -> Vec<DownloadItem> {
    let mut items = Vec::new();
    for index in 0..store.n_items() {
        let Some(object) = store.item(index) else {
            continue;
        };
        let Ok(boxed) = object.downcast::<gtk::glib::BoxedAnyObject>() else {
            continue;
        };
        let item = boxed
            .try_borrow::<DownloadItem>()
            .map(|item| item.clone())
            .ok();
        if let Some(item) = item {
            items.push(item);
        }
    }
    items
}

fn open_folder_of(window: &adw::ApplicationWindow, path: &str) {
    if path.is_empty() {
        return;
    }
    let folder = std::path::Path::new(path)
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from(path));
    let uri = match gtk::glib::filename_to_uri(&folder, None::<&str>) {
        Ok(uri) => uri.to_string(),
        Err(err) => {
            let toast = adw::Toast::new(&format!("No se pudo abrir la carpeta: {err}"));
            let _ = window;
            let _ = toast;
            return;
        }
    };
    if let Err(err) =
        gtk::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk::gio::AppLaunchContext>)
    {
        let toast = adw::Toast::new(&format!("No se pudo abrir la carpeta: {err}"));
        let _ = window;
        let _ = toast;
    }
}

/// Minimal parsing of one `download.event` notification.
struct DownloadEvent {
    seq_id: u64,
    event_type: String,
    task_id: Option<String>,
    data: Value,
}

impl DownloadEvent {
    fn parse(params: Value) -> Option<DownloadEvent> {
        Some(DownloadEvent {
            seq_id: params.get("seq_id").and_then(Value::as_u64)?,
            event_type: params.get("event_type")?.as_str()?.to_string(),
            task_id: params
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            data: params.get("data").cloned().unwrap_or(Value::Null),
        })
    }

    fn progress(&self) -> Option<ProgressUpdate> {
        serde_json::from_value(self.data.clone()).ok()
    }
}

impl DownloadStatus {
    /// Parses a state coming from an event payload.
    fn from_wire(state: &str) -> DownloadStatus {
        serde_json::from_value::<DownloadStatus>(Value::String(state.to_string()))
            .unwrap_or(DownloadStatus::Unknown)
    }
}

/// Segments of a status answer, exposed for the detail page and tests.
#[allow(dead_code)]
pub(crate) fn segments_of(item: &DownloadItem) -> &[SegmentItem] {
    &item.segments
}
