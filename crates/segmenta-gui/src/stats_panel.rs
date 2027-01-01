//! Local statistics panel (Fase 5, item 4): totals, counts by type and
//! by category, and the daily series of the last 30 days.
//!
//! The panel only renders what the daemon aggregates through
//! `stats.summary`; every figure is computed locally by the daemon from
//! its own database, and the panel itself fetches nothing.

use crate::adw::prelude::*;
use crate::client::{Client, RequestBus};
use crate::{adw, gtk};
use segmenta_i18n::{tr, Msg};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

/// The `stats.summary` answer, as the panel paints it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatsData {
    /// Total number of tasks.
    pub downloads: i64,
    /// Completed tasks.
    pub completed: i64,
    /// Failed tasks.
    pub failed: i64,
    /// Cancelled tasks.
    pub cancelled: i64,
    /// Payload bytes of the completed tasks.
    pub bytes_downloaded: i64,
    /// Count per status present.
    pub by_status: BTreeMap<String, i64>,
    /// Count per download type present.
    pub by_type: BTreeMap<String, i64>,
    /// Count per category; tasks without one come under `none`.
    pub by_category: BTreeMap<String, i64>,
    /// Daily buckets: (date, completed, bytes), oldest first.
    pub last_30_days: Vec<(String, i64, i64)>,
}

pub(crate) struct StatsPanel {
    pub(crate) window: adw::Window,
    pub(crate) list: gtk::ListBox,
    pub(crate) error: gtk::Label,
    pub(crate) data: Rc<RefCell<Option<StatsData>>>,
    /// The rendered lines, in the order the list paints them.
    pub(crate) lines: Rc<RefCell<Vec<String>>>,
}

fn locale() -> segmenta_i18n::Locale {
    segmenta_i18n::current()
}

/// Display name of one category key: the daemon's `none` is the absence
/// of a category, so it gets the localized word instead of the key.
fn category_label(key: &str) -> String {
    if key == "none" {
        tr(locale(), Msg::StatsNoCategory).to_string()
    } else {
        key.to_string()
    }
}

/// The lines the panel paints for one summary, in order: the totals,
/// then the tables by status, by type and by category, then the daily
/// series. Pure, so the tests read exactly what the user sees.
pub fn render_lines(data: &StatsData) -> Vec<String> {
    let loc = locale();
    let mut lines = vec![
        format!("{}: {}", tr(loc, Msg::StatsDownloads), data.downloads),
        format!("{}: {}", tr(loc, Msg::FilterCompleted), data.completed),
        format!("{}: {}", tr(loc, Msg::FilterFailed), data.failed),
        format!("{}: {}", tr(loc, Msg::FilterCancelled), data.cancelled),
        format!(
            "{}: {}",
            tr(loc, Msg::StatsBytesDownloaded),
            data.bytes_downloaded
        ),
        tr(loc, Msg::StatsByStatus).to_string(),
    ];
    for (status, count) in &data.by_status {
        lines.push(format!("{status}: {count}"));
    }
    lines.push(tr(loc, Msg::StatsByType).to_string());
    for (kind, count) in &data.by_type {
        lines.push(format!("{kind}: {count}"));
    }
    lines.push(tr(loc, Msg::StatsByCategory).to_string());
    for (category, count) in &data.by_category {
        lines.push(format!("{}: {count}", category_label(category)));
    }
    lines.push(tr(loc, Msg::StatsLast30Days).to_string());
    for (date, completed, bytes) in &data.last_30_days {
        lines.push(format!("{date}: {completed} — {bytes}"));
    }
    lines
}

impl StatsPanel {
    pub(crate) fn build(parent: &adw::ApplicationWindow) -> StatsPanel {
        let window = adw::Window::builder()
            .transient_for(parent)
            .title(tr(locale(), Msg::Statistics))
            .default_width(460)
            .default_height(520)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
        body.set_margin_top(16);
        body.set_margin_bottom(16);
        body.set_margin_start(16);
        body.set_margin_end(16);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        scrolled.set_child(Some(&list));
        body.append(&scrolled);

        let error = gtk::Label::new(None);
        error.set_xalign(0.0);
        error.set_wrap(true);
        error.add_css_class("error");
        error.set_visible(false);
        body.append(&error);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let close = gtk::Button::with_label(tr(locale(), Msg::CloseAction));
        actions.append(&close);
        body.append(&actions);

        window.set_content(Some(&body));

        let panel = StatsPanel {
            window: window.clone(),
            list,
            error,
            data: Rc::new(RefCell::new(None)),
            lines: Rc::new(RefCell::new(Vec::new())),
        };
        let handle = window.clone();
        close.connect_clicked(move |_| handle.close());
        panel
    }

    pub(crate) fn fill(&self, data: StatsData) {
        while let Some(child) = self.list.row_at_index(0) {
            self.list.remove(&child);
        }
        let lines = render_lines(&data);
        for (index, line) in lines.iter().enumerate() {
            let item = gtk::ListBoxRow::new();
            let label = gtk::Label::new(Some(line));
            label.set_xalign(0.0);
            // The totals open the panel and the section titles split the
            // tables: both read as headings, the rest as plain rows.
            if index < 5 || line.ends_with(':') {
                label.add_css_class("heading");
            }
            item.set_child(Some(&label));
            self.list.append(&item);
        }
        *self.lines.borrow_mut() = lines;
        *self.data.borrow_mut() = Some(data);
    }

    pub(crate) fn show_error(&self, message: Option<&str>) {
        match message {
            Some(text) => {
                self.error.set_label(text);
                self.error.set_visible(true);
            }
            None => {
                self.error.set_label("");
                self.error.set_visible(false);
            }
        }
    }
}

/// Parse one `stats.summary` answer into the panel's data.
pub(crate) fn summary_from(value: &Value) -> StatsData {
    let counts = |map: &Value| -> BTreeMap<String, i64> {
        map.as_object()
            .map(|entries| {
                entries
                    .iter()
                    .map(|(key, count)| (key.clone(), count.as_i64().unwrap_or(0)))
                    .collect()
            })
            .unwrap_or_default()
    };
    StatsData {
        downloads: value["totals"]["downloads"].as_i64().unwrap_or(0),
        completed: value["totals"]["completed"].as_i64().unwrap_or(0),
        failed: value["totals"]["failed"].as_i64().unwrap_or(0),
        cancelled: value["totals"]["cancelled"].as_i64().unwrap_or(0),
        bytes_downloaded: value["totals"]["bytes_downloaded"].as_i64().unwrap_or(0),
        by_status: counts(&value["by_status"]),
        by_type: counts(&value["by_type"]),
        by_category: counts(&value["by_category"]),
        last_30_days: value["last_30_days"]
            .as_array()
            .map(|days| {
                days.iter()
                    .map(|day| {
                        (
                            day["date"].as_str().unwrap_or_default().to_string(),
                            day["completed"].as_i64().unwrap_or(0),
                            day["bytes"].as_i64().unwrap_or(0),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Request the summary and refill the panel.
pub(crate) fn reload(panel: &Rc<StatsPanel>, client: &Arc<dyn Client>) {
    let bus = RequestBus::new();
    bus.spawn(client, "stats.summary", json!({}));
    let panel = Rc::clone(panel);
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
        if let Some((_, result)) = bus.take().into_iter().next() {
            match result {
                Ok(value) => {
                    panel.show_error(None);
                    panel.fill(summary_from(&value));
                }
                Err(_) => panel.show_error(Some(tr(locale(), Msg::StatsLoadError))),
            }
            return gtk::glib::ControlFlow::Break;
        }
        gtk::glib::ControlFlow::Continue
    });
}
