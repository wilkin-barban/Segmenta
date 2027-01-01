//! The visible half of the self-update (0.8.1): the "what's new" dialog the
//! banner opens, the Markdown→Pango conversion of the release notes and the
//! localized labels of the update history.
//!
//! The notes are the body of the GitHub Release (see
//! `packaging/release-notes-guide.md`): written for the user, so the
//! conversion is a conservative subset — headings, lists, bold, italic, code
//! and links survive; tables degrade to plain lines; anything else is shown
//! as literal text, escaped.

use std::rc::Rc;

use serde_json::Value;

use adw::prelude::*;

use crate::{adw, gtk};
use segmenta_i18n::{tr, Locale, Msg};

pub fn locale() -> Locale {
    segmenta_i18n::current()
}

/// Escape the three characters Pango markup cannot show raw.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Inline markup of one already-escaped line: `**bold**`, `*italic*`,
/// `` `code` `` and `[text](url)` links. Unbalanced marks stay literal.
fn inline(escaped: &str) -> String {
    let mut out = String::with_capacity(escaped.len() + 16);
    let chars: Vec<char> = escaped.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if let Some(end) = find_pair(&chars, i + 2, &['*', '*']) {
                out.push_str("<b>");
                out.extend(&chars[i + 2..end]);
                out.push_str("</b>");
                i = end + 2;
                continue;
            }
        }
        if chars[i] == '*' {
            if let Some(end) = find_char(&chars, i + 1, '*') {
                out.push_str("<i>");
                out.extend(&chars[i + 1..end]);
                out.push_str("</i>");
                i = end + 1;
                continue;
            }
        }
        if chars[i] == '`' {
            if let Some(end) = find_char(&chars, i + 1, '`') {
                out.push_str("<tt>");
                out.extend(&chars[i + 1..end]);
                out.push_str("</tt>");
                i = end + 1;
                continue;
            }
        }
        if chars[i] == '[' {
            if let Some((text_end, url_end)) = find_link(&chars, i) {
                let text: String = chars[i + 1..text_end].iter().collect();
                let url: String = chars[text_end + 2..url_end].iter().collect();
                out.push_str(&format!("<a href=\"{url}\">{text}</a>"));
                i = url_end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn find_pair(chars: &[char], from: usize, pair: &[char; 2]) -> Option<usize> {
    let mut i = from;
    while i + 1 < chars.len() {
        if chars[i] == pair[0] && chars[i + 1] == pair[1] {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_char(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|&i| chars[i] == target)
}

/// `[text](url)` starting at `open`: returns (index of `]`, index of `)`).
fn find_link(chars: &[char], open: usize) -> Option<(usize, usize)> {
    let text_end = find_char(chars, open + 1, ']')?;
    if chars.get(text_end + 1) != Some(&'(') {
        return None;
    }
    let url_end = find_char(chars, text_end + 2, ')')?;
    Some((text_end, url_end))
}

/// Convert a release body to the Pango markup subset the dialog renders.
pub fn markdown_to_pango(markdown: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for raw_line in markdown.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.starts_with('|')
            && trimmed.ends_with('|')
            && trimmed
                .chars()
                .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
        {
            // A table separator row (|---|---|) carries no text.
            continue;
        }
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            // A table row degrades to one line of cells.
            let cells: Vec<&str> = trimmed
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect();
            out.push(inline(&escape(&cells.join(" · "))));
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            out.push(format!("<b>{}</b>", inline(&escape(heading))));
        } else if let Some(heading) = trimmed.strip_prefix("## ") {
            out.push(format!(
                "<b><span size=\"large\">{}</span></b>",
                inline(&escape(heading))
            ));
        } else if let Some(heading) = trimmed.strip_prefix("# ") {
            out.push(format!(
                "<b><span size=\"x-large\">{}</span></b>",
                inline(&escape(heading))
            ));
        } else if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            out.push(format!("• {}", inline(&escape(item))));
        } else {
            out.push(inline(&escape(trimmed)));
        }
    }
    out.join("\n")
}

/// Localized label of one history event word; unknown words stay verbatim.
pub fn history_event_label(locale: Locale, event: &str) -> String {
    let msg = match event {
        "found" => Msg::UpdateEventFound,
        "downloaded" => Msg::UpdateEventDownloaded,
        "verified" => Msg::UpdateEventVerified,
        "installed" => Msg::UpdateEventInstalled,
        "install_failed" => Msg::UpdateEventInstallFailed,
        "download_failed" => Msg::UpdateEventDownloadFailed,
        "verify_failed" => Msg::UpdateEventVerifyFailed,
        "postponed" => Msg::UpdateEventPostponed,
        "skipped" => Msg::UpdateEventSkipped,
        "extension_prepared" => Msg::UpdateEventExtensionPrepared,
        "rollback_ready" => Msg::UpdateEventRollbackReady,
        "install_requested" => Msg::UpdateEventInstallRequested,
        _ => return event.to_string(),
    };
    tr(locale, msg).to_string()
}

/// `DD/MM/YYYY HH:MM` in local time for a milliseconds stamp; "never" for 0.
pub fn format_time_ms(ms: u64) -> String {
    if ms == 0 {
        return tr(locale(), Msg::UpdateNever).to_string();
    }
    match gtk::glib::DateTime::from_unix_local((ms / 1000) as i64) {
        Ok(moment) => moment
            .format("%d/%m/%Y %H:%M")
            .map(|text| text.to_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// The dialog behind the banner's button: the release notes, the GitHub
/// fallback link and the two decisions. `on_action` receives "apply" or
/// "postpone"; the dialog closes itself either way.
pub fn notes_dialog(status: &Value, on_action: Rc<dyn Fn(&str)>) -> adw::Dialog {
    let locale = locale();
    let version = status
        .get("latest")
        .and_then(|latest| latest.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let notes = status
        .get("latest")
        .and_then(|latest| latest.get("notes"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let html_url = status
        .get("latest")
        .and_then(|latest| latest.get("html_url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let phase = status
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let dialog = adw::Dialog::builder()
        .title(tr(locale, Msg::UpdateWhatsNew).replace("{version}", &version))
        .content_width(560)
        .content_height(520)
        .build();

    let header = adw::HeaderBar::new();
    let not_now = gtk::Button::with_label(tr(locale, Msg::UpdateNotNow));
    header.pack_start(&not_now);
    let apply = gtk::Button::with_label(tr(locale, Msg::UpdateNow));
    apply.add_css_class("suggested-action");
    apply.set_sensitive(phase == "ready");
    header.pack_end(&apply);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_start(18)
        .margin_end(18)
        .margin_top(12)
        .margin_bottom(18)
        .build();
    if phase != "ready" {
        let phase_text = if phase == "downloading" {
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
            format!(
                "{} {percent}%",
                tr(locale, Msg::UpdateDownloadingBanner).replace("{version}", &version)
            )
        } else {
            tr(locale, Msg::UpdateDownloadingBanner).replace("{version}", &version)
        };
        let phase_label = gtk::Label::builder()
            .label(phase_text)
            .halign(gtk::Align::Start)
            .build();
        phase_label.add_css_class("dim-label");
        body.append(&phase_label);
    }
    let notes_label = gtk::Label::builder()
        .use_markup(true)
        .label(markdown_to_pango(&notes))
        .wrap(true)
        .xalign(0.0)
        .valign(gtk::Align::Start)
        .build();
    body.append(&notes_label);
    if !html_url.is_empty() {
        let link = gtk::LinkButton::builder()
            .uri(html_url)
            .label(tr(locale, Msg::UpdateSeeOnGithub))
            .halign(gtk::Align::Start)
            .build();
        body.append(&link);
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&body)
        .vexpand(true)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scrolled));
    dialog.set_child(Some(&toolbar));

    {
        let dialog = dialog.clone();
        let on_action = Rc::clone(&on_action);
        apply.connect_clicked(move |_| {
            on_action("apply");
            dialog.close();
        });
    }
    {
        let dialog = dialog.clone();
        not_now.connect_clicked(move |_| {
            on_action("postpone");
            dialog.close();
        });
    }
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_subset_survives_and_html_is_escaped() {
        let pango = markdown_to_pango(
            "## Novedades\n\n- Todo **se actualiza** solo.\n- Mira `update.status`.\n\n<script>alert(1)</script>",
        );
        assert!(
            pango.contains("<span size=\"large\">Novedades</span>"),
            "{pango}"
        );
        assert!(
            pango.contains("• Todo <b>se actualiza</b> solo."),
            "{pango}"
        );
        assert!(pango.contains("<tt>update.status</tt>"), "{pango}");
        assert!(pango.contains("&lt;script&gt;"), "{pango}");
        assert!(!pango.contains("<script>"), "{pango}");
    }

    #[test]
    fn tables_degrade_to_lines_and_links_become_anchors() {
        let pango =
            markdown_to_pango("| A | B |\n|---|---|\n| 1 | 2 |\n\n[Guía](https://example.test/g)");
        assert!(pango.contains("A · B"), "{pango}");
        assert!(pango.contains("1 · 2"), "{pango}");
        assert!(
            pango.contains("<a href=\"https://example.test/g\">Guía</a>"),
            "{pango}"
        );
    }
}
