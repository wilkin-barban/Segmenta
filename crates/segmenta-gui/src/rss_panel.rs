//! RSS subscriptions panel: list, add, edit, remove and check, with a visible failure.
//!
//! The panel talks to the daemon through the same IPC the CLI uses
//! (`rss.feed.list`, `rss.feed.add`, `rss.feed.update`, `rss.feed.remove`,
//! `rss.check_now`); it never fetches a feed itself, so the SSRF rules stay
//! in one place. Editing reuses the add form, preloaded with the feed's
//! current values, and saves through `rss.feed.update`, so the feed keeps
//! its id and its seen history (Fase 5, ítem 5).

use crate::adw::prelude::*;
use crate::client::{Client, RequestBus};
use crate::{adw, gtk};
use segmenta_i18n::{tr, Msg};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// One row of the panel, as the tests read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RssRow {
    /// Feed id.
    pub feed_id: String,
    /// Display name.
    pub name: String,
    /// Feed URL.
    pub url: String,
    /// Destination directory.
    pub destination: String,
    /// Title filter, when the feed has one.
    pub filter: Option<String>,
    /// Minutes between polls.
    pub interval_minutes: u32,
    /// Last poll, when it happened.
    pub last_checked: Option<i64>,
    /// Stable code of the last failed poll, persisted by the daemon (Fase 3).
    pub last_error: Option<String>,
    /// When that failure happened, in seconds since the epoch.
    pub last_error_at: Option<i64>,
}

pub(crate) struct RssPanel {
    pub(crate) window: adw::Window,
    pub(crate) list: gtk::ListBox,
    pub(crate) error: gtk::Label,
    pub(crate) rows: Rc<RefCell<Vec<RssRow>>>,
    /// The add form, which is also the edit form.
    pub(crate) name_entry: gtk::Entry,
    /// URL field of the form.
    pub(crate) url_entry: gtk::Entry,
    /// Filter field of the form.
    pub(crate) filter_entry: gtk::Entry,
    /// Destination field of the form.
    pub(crate) destination_entry: gtk::Entry,
    /// Interval field of the form, in minutes.
    pub(crate) interval_entry: gtk::Entry,
    /// Button under the form: adds, or saves while a feed is being edited.
    pub(crate) add_button: gtk::Button,
    /// Button that loads the selected feed into the form for editing.
    pub(crate) edit_button: gtk::Button,
    /// Feed being edited, when the form is in edit mode.
    pub(crate) editing: Rc<RefCell<Option<String>>>,
}

fn locale() -> segmenta_i18n::Locale {
    segmenta_i18n::current()
}

impl RssPanel {
    pub(crate) fn build(parent: &adw::ApplicationWindow) -> RssPanel {
        let window = adw::Window::builder()
            .transient_for(parent)
            .title("Suscripciones RSS")
            .default_width(460)
            .default_height(520)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
        body.set_margin_top(16);
        body.set_margin_bottom(16);
        body.set_margin_start(16);
        body.set_margin_end(16);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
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
        let check = gtk::Button::with_label("Comprobar ahora");
        let edit = gtk::Button::with_label(tr(locale(), Msg::Edit));
        let remove = gtk::Button::with_label("Quitar");
        let close = gtk::Button::with_label("Cerrar");
        actions.append(&check);
        actions.append(&edit);
        actions.append(&remove);
        actions.append(&close);
        body.append(&actions);

        let form = gtk::Grid::new();
        form.set_row_spacing(6);
        form.set_column_spacing(8);
        let name = gtk::Entry::new();
        name.set_placeholder_text(Some("Nombre"));
        let url = gtk::Entry::new();
        url.set_placeholder_text(Some("https://sitio/feed.xml"));
        let filter = gtk::Entry::new();
        filter.set_placeholder_text(Some("Filtro (1080p|x265)"));
        let destination = gtk::Entry::new();
        destination.set_placeholder_text(Some("Destino absoluto"));
        let interval = gtk::Entry::new();
        interval.set_placeholder_text(Some("Intervalo (min)"));
        for (row, entry) in [
            (0, &name),
            (1, &url),
            (2, &filter),
            (3, &destination),
            (4, &interval),
        ] {
            form.attach(entry, 0, row, 1, 1);
        }
        body.append(&form);
        let add = gtk::Button::with_label("Agregar suscripción");
        body.append(&add);

        window.set_content(Some(&body));

        let panel = RssPanel {
            window: window.clone(),
            list,
            error,
            rows: Rc::new(RefCell::new(Vec::new())),
            name_entry: name,
            url_entry: url,
            filter_entry: filter,
            destination_entry: destination,
            interval_entry: interval,
            add_button: add,
            edit_button: edit,
            editing: Rc::new(RefCell::new(None)),
        };
        let handle = window.clone();
        close.connect_clicked(move |_| handle.close());
        panel
    }

    /// Load one feed into the form and switch it to edit mode: saving now
    /// updates this feed instead of adding a new one.
    pub(crate) fn preload(&self, row: &RssRow) {
        self.name_entry.set_text(&row.name);
        self.url_entry.set_text(&row.url);
        self.filter_entry
            .set_text(row.filter.as_deref().unwrap_or(""));
        self.destination_entry.set_text(&row.destination);
        self.interval_entry
            .set_text(&row.interval_minutes.to_string());
        *self.editing.borrow_mut() = Some(row.feed_id.clone());
        self.add_button.set_label(tr(locale(), Msg::SaveAction));
    }

    /// Leave edit mode and empty the form, back to adding subscriptions.
    pub(crate) fn clear_editing(&self) {
        *self.editing.borrow_mut() = None;
        for entry in [
            &self.name_entry,
            &self.url_entry,
            &self.filter_entry,
            &self.destination_entry,
            &self.interval_entry,
        ] {
            entry.set_text("");
        }
        self.add_button.set_label("Agregar suscripción");
    }

    /// Feed the form is editing, when it is in edit mode.
    pub(crate) fn editing_id(&self) -> Option<String> {
        self.editing.borrow().clone()
    }

    /// What the form currently holds: (name, url, filter, destination, interval).
    pub(crate) fn form_values(&self) -> (String, String, String, String, String) {
        (
            self.name_entry.text().to_string(),
            self.url_entry.text().to_string(),
            self.filter_entry.text().to_string(),
            self.destination_entry.text().to_string(),
            self.interval_entry.text().to_string(),
        )
    }

    pub(crate) fn fill(&self, rows: Vec<RssRow>) {
        while let Some(child) = self.list.row_at_index(0) {
            self.list.remove(&child);
        }
        for row in &rows {
            let item = gtk::ListBoxRow::new();
            let boxed = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let title = gtk::Label::new(Some(&row.name));
            title.set_xalign(0.0);
            let detail = gtk::Label::new(Some(&format!(
                "{} → {}{}",
                row.url,
                row.destination,
                match row.last_checked {
                    Some(stamp) => format!(" (último sondeo: {stamp})"),
                    None => " (sin sondear)".to_string(),
                }
            )));
            detail.set_xalign(0.0);
            detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
            detail.add_css_class("dim-label");
            boxed.append(&title);
            boxed.append(&detail);
            // The daemon persists the last error per feed (Fase 3): it stays on
            // the feed itself instead of vanishing with the check answer.
            if let Some(code) = &row.last_error {
                let when = row
                    .last_error_at
                    .map(|stamp| format!(" ({stamp})"))
                    .unwrap_or_default();
                let error = gtk::Label::new(Some(&format!("Último error: {code}{when}")));
                error.set_xalign(0.0);
                error.set_wrap(true);
                error.add_css_class("error");
                boxed.append(&error);
            }
            item.set_child(Some(&boxed));
            self.list.append(&item);
        }
        *self.rows.borrow_mut() = rows;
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

/// Parse one `rss.feed.list` answer into rows.
pub(crate) fn rows_from(value: &Value) -> Vec<RssRow> {
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| RssRow {
                    feed_id: row["feed_id"].as_str().unwrap_or_default().to_string(),
                    name: row["name"].as_str().unwrap_or_default().to_string(),
                    url: row["url"].as_str().unwrap_or_default().to_string(),
                    destination: row["destination"].as_str().unwrap_or_default().to_string(),
                    filter: row["filter"].as_str().map(str::to_string),
                    interval_minutes: row["interval_minutes"].as_u64().unwrap_or(60) as u32,
                    last_checked: row["last_checked_at"].as_i64(),
                    last_error: row["last_error"].as_str().map(str::to_string),
                    last_error_at: row["last_error_at"].as_i64(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Request the list and refill the panel.
pub(crate) fn reload(panel: &Rc<RssPanel>, client: &Arc<dyn Client>) {
    let bus = RequestBus::new();
    bus.spawn(client, "rss.feed.list", json!({}));
    let panel = Rc::clone(panel);
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
        if let Some((_, Ok(value))) = bus.take().into_iter().next() {
            let rows = rows_from(&value);
            panel.fill(rows);
            return gtk::glib::ControlFlow::Break;
        }
        gtk::glib::ControlFlow::Continue
    });
}

/// Turn a `rss.check_now` answer into the message the panel shows, if any failed.
pub(crate) fn check_message(value: &Value) -> Option<String> {
    let failed = value["failed"].as_u64().unwrap_or(0);
    if failed == 0 {
        return None;
    }
    let code = value["error"].as_str().unwrap_or("ERR_RSS_UNREACHABLE");
    Some(format!("{failed} feed(s) no se pudieron leer ({code})"))
}
