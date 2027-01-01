//! Preferences dialog.
//!
//! Every control saves immediately with `settings.update` (idiomatic
//! Libadwaita: no explicit save button) and any daemon rejection is shown as a
//! toast coming from the JSON-RPC error, for example an out-of-range value.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use adw::prelude::*;

use crate::client::{Client, RequestBus};
use crate::model::Settings;
use crate::{adw, gtk};
use segmenta_i18n::{tr, Locale, Msg};

pub fn locale() -> segmenta_i18n::Locale {
    segmenta_i18n::current()
}

/// Opens the preferences dialog over `parent`.
pub fn present(
    parent: &adw::ApplicationWindow,
    client: Arc<dyn Client>,
    settings: Settings,
    on_saved: Rc<dyn Fn(Settings)>,
) -> adw::PreferencesDialog {
    let dialog = adw::PreferencesDialog::builder()
        .title(tr(locale(), Msg::Preferences))
        // Seven pages with suffixes need room: at 640 Adw collapses to a bottom
        // switcher that clips tabs and squeezes row titles to one character per line.
        .content_width(960)
        .content_height(760)
        .search_enabled(false)
        .build();

    let bus = Rc::new(RequestBus::new());
    let browser_bus = Rc::new(RequestBus::new());

    // ---------------------------------------------------------------- General
    let general = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::PrefsGeneral))
        .icon_name("emblem-system-symbolic")
        .build();
    let storage = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsFolders))
        .build();

    let download_dir = adw::ActionRow::builder()
        .title(tr(locale(), Msg::DownloadFolder))
        .subtitle(settings.download_dir.clone())
        .activatable(true)
        .build();
    download_dir.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
    storage.add(&download_dir);
    general.add(&storage);

    // Category folders (Fase 5, item 1): the switch and one folder row per
    // category, saving through `settings.update` like every other control.
    let categories = categories_group(
        parent,
        &settings,
        Rc::new({
            let bus = Rc::clone(&bus);
            let client = Arc::clone(&client);
            move |patch: Value| {
                bus.spawn(&client, "settings.update", patch);
            }
        }),
    );
    general.add(&categories.group);

    let session = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::SessionSection))
        .build();
    let autostart = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::Autostart))
        .subtitle(tr(locale(), Msg::AutostartHint))
        .active(settings.autostart)
        .build();
    session.add(&autostart);
    general.add(&session);

    // -------------------------------------------------- Connections and limits
    let network = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::PrefsConnectionsSection))
        .icon_name("network-transmit-receive-symbolic")
        .build();
    let limits = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsTransfer))
        .description(tr(locale(), Msg::RetriesHint))
        .build();

    let max_connections = adw::SpinRow::with_range(1.0, 128.0, 1.0);
    max_connections.set_title(tr(locale(), Msg::ConnectionsPerDownload));
    max_connections.set_subtitle(tr(locale(), Msg::ConnectionsRangeHint));
    max_connections.set_value(f64::from(settings.max_connections.clamp(1, 128)));
    limits.add(&max_connections);

    let speed_limit = adw::SpinRow::with_range(0.0, 1_000_000.0, 128.0);
    speed_limit.set_title(tr(locale(), Msg::SpeedLimit));
    speed_limit.set_subtitle(tr(locale(), Msg::SpeedLimitHint));
    speed_limit.set_value(settings.speed_limit_kib() as f64);
    limits.add(&speed_limit);

    let retries = adw::SpinRow::with_range(0.0, 50.0, 1.0);
    retries.set_title(tr(locale(), Msg::RetriesPerTask));
    retries.set_value(f64::from(settings.max_retries));
    limits.add(&retries);
    network.add(&limits);

    let proxy = adw::PreferencesGroup::builder().title("Proxy").build();
    let proxy_mode = adw::ActionRow::builder()
        .title(tr(locale(), Msg::ProxyMode))
        .subtitle(&settings.proxy_mode)
        .build();
    proxy.add(&proxy_mode);
    let proxy_url = adw::ActionRow::builder()
        .title(tr(locale(), Msg::ProxyServer))
        .subtitle(
            settings
                .proxy_url
                .clone()
                .unwrap_or_else(|| "—".to_string()),
        )
        .build();
    proxy.add(&proxy_url);
    let local = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::AllowLocal))
        .subtitle(tr(locale(), Msg::AllowLocalHint))
        .active(settings.allow_local_downloads)
        .build();
    proxy.add(&local);
    network.add(&proxy);

    // ------------------------------------------------------------------- VPN
    //
    // The interface lives here because the kill switch reads it from the daemon; the
    // header pill repaints from `vpn.status` as soon as the settings round trip lands.
    let vpn = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsVpn))
        .description(tr(locale(), Msg::VpnKillSwitchHint))
        .build();
    let vpn_interface = adw::EntryRow::builder()
        .title(tr(locale(), Msg::VpnInterface))
        .text(settings.vpn_interface.clone())
        .build();
    vpn.add(&vpn_interface);
    network.add(&vpn);

    // -------------------------------------------------------------- Torrents
    //
    // `torrent_sequential` existed in the daemon with no control anywhere: the
    // switch is the whole surface, the daemon does the prioritizing.
    let torrents = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsTorrents))
        .build();
    let torrent_sequential = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::TorrentSequential))
        .subtitle(tr(locale(), Msg::TorrentSequentialHint))
        .active(settings.torrent_sequential)
        .build();
    torrents.add(&torrent_sequential);
    network.add(&torrents);

    // ---------------------------------------------------------------- Debrid
    let debrid = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsDebrid))
        .description(tr(locale(), Msg::DebridHint))
        .build();
    let providers = gtk::StringList::new(&DEBRID_PROVIDERS);
    let current = DEBRID_PROVIDERS
        .iter()
        .position(|name| *name == settings.debrid_provider.as_str())
        .unwrap_or(0) as u32;
    let debrid_provider = adw::ComboRow::builder()
        .title(tr(locale(), Msg::DebridProvider))
        .model(&providers)
        .selected(current)
        .build();
    debrid.add(&debrid_provider);
    let debrid_token = adw::PasswordEntryRow::builder()
        .title(tr(locale(), Msg::DebridToken))
        .build();
    debrid.add(&debrid_token);
    // Removing the stored token is the other half of the token row (Fase 3):
    // `debrid.token.clear` existed in the daemon with no control anywhere.
    let debrid_clear = adw::ActionRow::builder()
        .title(tr(locale(), Msg::DebridClearToken))
        .activatable(true)
        .build();
    debrid.add(&debrid_clear);
    network.add(&debrid);

    // -------------------------------------------------------------- Browsers
    //
    // The page never guesses readiness: every row is the `extension.status`
    // `state` in plain language plus the three actions the contract already
    // exposes. There is no store and no signature, and the GUI says so instead
    // of implying that a manifest alone means "installed" (E1).
    let browser_handlers = BrowserHandlers {
        prepare: {
            let bus = Rc::clone(&browser_bus);
            let client = Arc::clone(&client);
            Rc::new(move |family: &str| {
                bus.spawn(&client, "extension.prepare", json!({ "family": family }));
            })
        },
        open: {
            let bus = Rc::clone(&browser_bus);
            let client = Arc::clone(&client);
            Rc::new(move |browser_id: &str| {
                bus.spawn(
                    &client,
                    "extension.open",
                    json!({ "browser_id": browser_id }),
                );
            })
        },
        copy_path: {
            let dialog = dialog.clone();
            let toast_locale = locale();
            Rc::new(move |path: &str| {
                dialog.clipboard().set_text(path);
                dialog.add_toast(adw::Toast::new(tr(toast_locale, Msg::ExtensionPathCopied)));
            })
        },
        install_native: {
            let bus = Rc::clone(&browser_bus);
            let client = Arc::clone(&client);
            Rc::new(move || {
                bus.spawn(&client, "extension.install-native", json!({}));
            })
        },
    };
    let browser_page = browsers_page(locale(), &json!({}), browser_handlers.clone());
    let browsers_page_widget = browser_page.page;
    let browsers_group = browser_page.group;
    browser_bus.spawn(&client, "extension.status", json!({}));

    // ------------------------------------------------------- Actualizaciones
    //
    // The self-update page (0.8.1) runs on its own bus: `update.status`
    // paints it, `update.check_now` and `update.skip` answer with a fresh
    // status, and the automatic-check switch persists through the settings
    // bus like every other preference.
    let update_bus = Rc::new(RequestBus::new());
    let update_handlers = UpdateHandlers {
        check_now: Rc::new({
            let bus = Rc::clone(&update_bus);
            let client = Arc::clone(&client);
            move || {
                bus.spawn(&client, "update.check_now", json!({}));
            }
        }),
        skip: Rc::new({
            let bus = Rc::clone(&update_bus);
            let client = Arc::clone(&client);
            move || {
                bus.spawn(&client, "update.skip", json!({}));
            }
        }),
        on_auto: Rc::new({
            let bus = Rc::clone(&bus);
            let client = Arc::clone(&client);
            move |active: bool| {
                bus.spawn(
                    &client,
                    "settings.update",
                    json!({ "update_auto_check": active }),
                );
            }
        }),
    };
    let updates = updates_page(
        locale(),
        &json!({}),
        settings.update_auto_check,
        update_handlers.clone(),
    );
    let updates_widget = updates.page;
    let updates_state_group = updates.state_group;
    let updates_history_group = updates.history_group;
    let updates_rows: Rc<std::cell::RefCell<Vec<adw::ActionRow>>> =
        Rc::new(std::cell::RefCell::new(updates.rows));
    let updates_history_rows: Rc<std::cell::RefCell<Vec<adw::ActionRow>>> =
        Rc::new(std::cell::RefCell::new(updates.history_rows));
    update_bus.spawn(&client, "update.status", json!({}));

    // ------------------------------------------------------------ Web capture
    let capture = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::PrefsCapture))
        .icon_name("web-browser-symbolic")
        .build();
    let capture_group = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsCapture))
        .description(tr(locale(), Msg::CaptureEnabledHint))
        .build();

    let capture_enabled = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::CaptureEnabled))
        .active(settings.capture_enabled)
        .build();
    capture_group.add(&capture_enabled);
    let capture_torrents = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::CaptureTorrents))
        .active(settings.capture_torrents)
        .build();
    capture_group.add(&capture_torrents);
    let capture_magnet = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::CaptureMagnet))
        .active(settings.capture_magnet)
        .build();
    capture_group.add(&capture_magnet);

    // Tokens are edited in a small dialog: the row only shows the current count.
    let extensions_row = adw::ActionRow::builder()
        .title(tr(locale(), Msg::CaptureExtensions))
        .subtitle(format!(
            "{} · {}",
            settings.capture_extensions.len(),
            tr(locale(), Msg::CaptureExtensionsHint)
        ))
        .build();
    let extensions_button = gtk::Button::with_label(tr(locale(), Msg::Edit));
    extensions_row.add_suffix(&extensions_button);
    extensions_row.set_activatable_widget(Some(&extensions_button));
    capture_group.add(&extensions_row);

    let denylist_row = adw::ActionRow::builder()
        .title(tr(locale(), Msg::DomainDenylist))
        .subtitle(format!(
            "{} · {}",
            settings.domain_denylist.len(),
            tr(locale(), Msg::DomainDenylistHint)
        ))
        .build();
    let denylist_button = gtk::Button::with_label(tr(locale(), Msg::Edit));
    denylist_row.add_suffix(&denylist_button);
    denylist_row.set_activatable_widget(Some(&denylist_button));
    capture_group.add(&denylist_row);
    capture.add(&capture_group);

    // -------------------------------------------------------------- About page
    let about = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::About))
        .icon_name("help-about-symbolic")
        .build();
    let info = adw::PreferencesGroup::new();
    let version = adw::ActionRow::builder()
        .title("Segmenta")
        .subtitle(tr(locale(), Msg::VersionLabel).replace("{}", env!("CARGO_PKG_VERSION")))
        .build();
    info.add(&version);
    let license = adw::ActionRow::builder()
        .title(tr(locale(), Msg::License))
        .subtitle("GPL-3.0-or-later")
        .build();
    info.add(&license);
    let website = adw::ActionRow::builder()
        .title(tr(locale(), Msg::Website))
        .subtitle("github.com/wilkin-barban/Segmenta")
        .activatable(true)
        .build();
    info.add(&website);
    let protocol = adw::ActionRow::builder()
        .title(tr(locale(), Msg::ProtocolLabel))
        .subtitle(tr(locale(), Msg::ProtocolValue))
        .build();
    info.add(&protocol);
    // `system.status` is informational: it fills this row and never blocks the
    // dialog while the daemon answers.
    let daemon_row = adw::ActionRow::builder()
        .title(tr(locale(), Msg::DaemonVersion))
        .subtitle(tr(locale(), Msg::Querying))
        .build();
    info.add(&daemon_row);
    about.add(&info);

    // Site logins: the page renders the entries it is given and sends changes through the
    // dialog's request bus. Loading the stored list on open is the remaining stitch.
    let site_login_bus = Rc::clone(&bus);
    let site_login_client = Arc::clone(&client);
    let site_login_call: RpcCall = Rc::new({
        let bus = Rc::clone(&site_login_bus);
        let client = Arc::clone(&site_login_client);
        move |method: &str, params: Value| {
            bus.spawn(&client, method, params);
        }
    });
    let site_logins = site_logins_page(&[], Rc::clone(&site_login_call));
    let antivirus = antivirus_page(
        parent,
        &settings,
        Rc::new({
            let bus = Rc::clone(&bus);
            let client = Arc::clone(&client);
            move |patch: Value| {
                bus.spawn(&client, "settings.update", patch);
            }
        }),
    );
    // Video downloads (Fase 1): cookies, subtitles and audio language. The page
    // persists immediately through `settings.update`, like every other page.
    let video = video_page(
        parent,
        &settings,
        Rc::new({
            let bus = Rc::clone(&bus);
            let client = Arc::clone(&client);
            move |patch: Value| {
                bus.spawn(&client, "settings.update", patch);
            }
        }),
    );
    // DNS settings: persists immediately through `settings.update`.
    let dns_save: Rc<dyn Fn(Value)> = Rc::new({
        let bus = Rc::clone(&bus);
        let client = Arc::clone(&client);
        move |patch: Value| {
            bus.spawn(&client, "settings.update", patch);
        }
    });
    let dns = dns_page(&DnsSettings::default(), Rc::clone(&dns_save));
    load_dns_settings(&dns, Arc::clone(&client));

    // Site rules: per-domain overrides for user agent and connections.
    let site_rule_bus = Rc::clone(&bus);
    let site_rule_client = Arc::clone(&client);
    let site_rule_call: RpcCall = Rc::new({
        let bus = Rc::clone(&site_rule_bus);
        let client = Arc::clone(&site_rule_client);
        move |method: &str, params: Value| {
            bus.spawn(&client, method, params);
        }
    });
    let site_rules = site_rules_page(&[], Rc::clone(&site_rule_call));
    load_site_rules(
        &site_rules.list,
        Arc::clone(&site_rule_client),
        Rc::clone(&site_rule_call),
    );

    // The stored logins are fetched when the dialog opens; a rejected call leaves the
    // empty state instead of pretending the list is authoritative.
    load_site_logins(
        &site_logins.list,
        Arc::clone(&site_login_client),
        Rc::clone(&site_login_call),
    );

    // The compact layout puts the page switcher at the bottom, over the content: every
    // page carries an inset as tall as that bar so its last row stays reachable.
    add_bottom_inset(&general);
    add_bottom_inset(&network);
    add_bottom_inset(&capture);
    add_bottom_inset(&browsers_page_widget);
    add_bottom_inset(&antivirus.page);
    add_bottom_inset(&video.page);
    add_bottom_inset(&dns.page);
    add_bottom_inset(&site_rules.page);
    add_bottom_inset(&site_logins.page);
    add_bottom_inset(&about);

    dialog.add(&general);
    dialog.add(&network);
    dialog.add(&capture);
    dialog.add(&browsers_page_widget);
    dialog.add(&antivirus.page);
    dialog.add(&video.page);
    dialog.add(&dns.page);
    dialog.add(&site_rules.page);
    dialog.add(&site_logins.page);
    dialog.add(&updates_widget);
    dialog.add(&about);

    // ------------------------------------------------------------ Save helpers
    //
    // One poller for the whole dialog: every control only enqueues the partial
    // `settings.update`, and the tick forwards the answer (or the JSON-RPC
    // error) to a toast. This keeps a single main-loop source alive and makes
    // rapid changes safe.
    let open = Rc::new(std::cell::Cell::new(true));
    let open_for_close = Rc::clone(&open);
    dialog.connect_closed(move |_| open_for_close.set(false));

    // Browsers poll: `extension.status` repaints the rows; `extension.prepare`,
    // `extension.open` and `extension.install-native` report back and ask for a
    // fresh status so every row shows its post-action state.
    let browser_views: Rc<std::cell::RefCell<Vec<BrowserRowView>>> =
        Rc::new(std::cell::RefCell::new(browser_page.rows));
    let browser_views_poll = Rc::clone(&browser_views);
    let browser_group_poll = browsers_group.clone();
    let browser_dialog_poll = dialog.clone();
    let browser_open_poll = Rc::clone(&open);
    let browser_locale = locale();
    let browser_handlers_poll = browser_handlers.clone();
    let refresh_poll_bus = Rc::clone(&browser_bus);
    let refresh_poll_client = Arc::clone(&client);
    let browser_poll = Rc::clone(&browser_bus);
    gtk::glib::timeout_add_local(Duration::from_millis(150), move || {
        if !browser_open_poll.get() {
            return gtk::glib::ControlFlow::Break;
        }
        for (_, result) in browser_poll.take() {
            match result {
                Ok(value) => {
                    if value.get("browsers").and_then(Value::as_array).is_some() {
                        for view in browser_views_poll.borrow_mut().drain(..) {
                            browser_group_poll.remove(&view.row);
                        }
                        let painted = fill_browser_rows(
                            &browser_group_poll,
                            browser_locale,
                            &value,
                            &browser_handlers_poll,
                        );
                        *browser_views_poll.borrow_mut() = painted;
                    } else if let Some(installed) = value.get("installed").and_then(Value::as_array)
                    {
                        // Refresh so every row shows its post-install state.
                        refresh_poll_bus.spawn(&refresh_poll_client, "extension.status", json!({}));
                        let errors = value
                            .get("errors")
                            .and_then(Value::as_array)
                            .map(|entries| entries.len())
                            .unwrap_or(0);
                        browser_dialog_poll.add_toast(adw::Toast::new(&format!(
                            "{}: {} · {}",
                            tr(browser_locale, Msg::InstallNative),
                            installed.len(),
                            errors
                        )));
                    } else if let Some(prepared) = value.get("prepared").and_then(Value::as_array) {
                        // The prepared folder is what `Copy path` hands over: repaint.
                        refresh_poll_bus.spawn(&refresh_poll_client, "extension.status", json!({}));
                        browser_dialog_poll.add_toast(adw::Toast::new(&format!(
                            "{}: {}",
                            tr(browser_locale, Msg::ExtensionPrepared),
                            prepared.len()
                        )));
                    }
                }
                Err(err) => browser_dialog_poll.add_toast(adw::Toast::new(&err.ui_message())),
            }
        }
        gtk::glib::ControlFlow::Continue
    });

    // Updates poll: every answer on the update bus is a status; repaint the
    // state rows and the history from it.
    let updates_poll = Rc::clone(&update_bus);
    let updates_open_poll = Rc::clone(&open);
    let updates_dialog_poll = dialog.clone();
    let updates_state_poll = updates_state_group.clone();
    let updates_history_poll = updates_history_group.clone();
    let updates_rows_poll = Rc::clone(&updates_rows);
    let updates_history_rows_poll = Rc::clone(&updates_history_rows);
    let updates_handlers_poll = update_handlers.clone();
    let updates_locale = locale();
    gtk::glib::timeout_add_local(Duration::from_millis(150), move || {
        if !updates_open_poll.get() {
            return gtk::glib::ControlFlow::Break;
        }
        for (_, result) in updates_poll.take() {
            match result {
                Ok(value) => {
                    if value.get("current_version").is_some() {
                        for row in updates_rows_poll.borrow_mut().drain(..) {
                            updates_state_poll.remove(&row);
                        }
                        *updates_rows_poll.borrow_mut() = fill_update_rows(
                            &updates_state_poll,
                            updates_locale,
                            &value,
                            &updates_handlers_poll,
                        );
                        for row in updates_history_rows_poll.borrow_mut().drain(..) {
                            updates_history_poll.remove(&row);
                        }
                        *updates_history_rows_poll.borrow_mut() =
                            fill_update_history(&updates_history_poll, updates_locale, &value);
                    }
                }
                Err(err) => updates_dialog_poll.add_toast(adw::Toast::new(&err.ui_message())),
            }
        }
        gtk::glib::ControlFlow::Continue
    });

    let bus_poll = Rc::clone(&bus);
    let dialog_poll = dialog.clone();
    let saved = Rc::clone(&on_saved);
    let open_poll = Rc::clone(&open);
    gtk::glib::timeout_add_local(Duration::from_millis(120), move || {
        if !open_poll.get() {
            return gtk::glib::ControlFlow::Break;
        }
        for (_, result) in bus_poll.take() {
            match result {
                Ok(value) => match serde_json::from_value::<Settings>(value) {
                    Ok(settings) => saved(settings),
                    Err(err) => dialog_poll.add_toast(adw::Toast::new(&format!(
                        "Respuesta inválida del daemon: {err}"
                    ))),
                },
                Err(err) => dialog_poll.add_toast(adw::Toast::new(&err.ui_message())),
            }
        }
        gtk::glib::ControlFlow::Continue
    });

    let save: Rc<dyn Fn(Value)> = {
        let bus = Rc::clone(&bus);
        let client = Arc::clone(&client);
        Rc::new(move |patch: Value| {
            bus.spawn(&client, "settings.update", patch);
        })
    };

    {
        // VPN interface: applied on Enter, so the daemon receives one complete value.
        let save_vpn = Rc::clone(&save);
        vpn_interface.connect_apply(move |row| {
            save_vpn(json!({ "vpn_interface": row.text().trim() }));
        });
    }
    {
        let save_sequential = Rc::clone(&save);
        torrent_sequential.connect_active_notify(move |row| {
            save_sequential(json!({ "torrent_sequential": row.is_active() }));
        });
    }
    {
        // Debrid provider is a plain setting; the token is a secret and goes elsewhere.
        let save_provider = Rc::clone(&save);
        debrid_provider.connect_selected_notify(move |row| {
            save_provider(json!({ "debrid_provider": debrid_provider_at(row.selected()) }));
        });
    }
    {
        // `debrid.token.set` writes the token to the keyring; clearing the row afterwards
        // keeps a secret out of a screenshot.
        let token_client = Arc::clone(&client);
        let token_row = debrid_token.clone();
        let provider_row = debrid_provider.clone();
        debrid_token.connect_apply(move |row| {
            let value = row.text().trim().to_string();
            if value.is_empty() {
                return;
            }
            let provider = debrid_provider_at(provider_row.selected());
            if provider == "none" {
                return;
            }
            let _ = token_client.request(
                "debrid.token.set",
                json!({ "provider": provider, "token": value }),
            );
            token_row.set_text("");
        });
    }

    {
        // Clearing the token goes to the keyring, like setting it does.
        let clear_client = Arc::clone(&client);
        let provider_row = debrid_provider.clone();
        debrid_clear.connect_activated(move |_| {
            let provider = debrid_provider_at(provider_row.selected());
            if provider == "none" {
                return;
            }
            let _ = clear_client.request("debrid.token.clear", json!({ "provider": provider }));
        });
    }

    let save_capture = Rc::clone(&save);
    capture_enabled.connect_active_notify(move |row| {
        save_capture(json!({ "capture_enabled": row.is_active() }));
    });
    let save_torrents = Rc::clone(&save);
    capture_torrents.connect_active_notify(move |row| {
        save_torrents(json!({ "capture_torrents": row.is_active() }));
    });
    let save_magnet = Rc::clone(&save);
    capture_magnet.connect_active_notify(move |row| {
        save_magnet(json!({ "capture_magnet": row.is_active() }));
    });

    let edit_extensions = {
        let dialog = dialog.clone();
        let save = Rc::clone(&save);
        let current = settings.capture_extensions.clone();
        let row = extensions_row.clone();
        let locale = locale();
        move || {
            edit_list(
                &dialog,
                tr(locale, Msg::CaptureExtensions),
                tr(locale, Msg::CaptureExtensionsHint),
                &current,
                {
                    let save = Rc::clone(&save);
                    let row = row.clone();
                    move |tokens: Vec<String>| {
                        row.set_subtitle(&format!("{}", tokens.len()));
                        save(json!({ "capture_extensions": tokens }));
                    }
                },
            );
        }
    };
    let edit_extensions_handle = edit_extensions.clone();
    extensions_button.connect_clicked(move |_| edit_extensions_handle());
    extensions_row.connect_activated({
        let edit = edit_extensions.clone();
        move |_| edit()
    });

    let edit_denylist = {
        let dialog = dialog.clone();
        let save = Rc::clone(&save);
        let current = settings.domain_denylist.clone();
        let row = denylist_row.clone();
        let locale = locale();
        move || {
            edit_list(
                &dialog,
                tr(locale, Msg::DomainDenylist),
                tr(locale, Msg::DomainDenylistHint),
                &current,
                {
                    let save = Rc::clone(&save);
                    let row = row.clone();
                    move |tokens: Vec<String>| {
                        row.set_subtitle(&format!("{}", tokens.len()));
                        save(json!({ "domain_denylist": tokens }));
                    }
                },
            );
        }
    };
    let edit_denylist_handle = edit_denylist.clone();
    denylist_button.connect_clicked(move |_| edit_denylist_handle());
    denylist_row.connect_activated({
        let edit = edit_denylist.clone();
        move |_| edit()
    });

    let save_autostart = Rc::clone(&save);
    autostart.connect_active_notify(move |row| {
        save_autostart(json!({ "autostart": row.is_active() }));
    });

    let save_connections = Rc::clone(&save);
    max_connections.connect_value_notify(move |row| {
        let value = row.value().round().clamp(1.0, 32.0) as u32;
        save_connections(json!({ "max_connections": value }));
    });

    let save_speed = Rc::clone(&save);
    speed_limit.connect_value_notify(move |row| {
        let kib = row.value().max(0.0).round() as u64;
        save_speed(json!({ "global_speed_limit_bps": Settings::speed_limit_bps(kib) }));
    });

    let save_retries = Rc::clone(&save);
    retries.connect_value_notify(move |row| {
        let value = row.value().max(0.0).round() as u32;
        save_retries(json!({ "max_retries": value }));
    });

    let save_local = Rc::clone(&save);
    local.connect_active_notify(move |row| {
        save_local(json!({ "allow_local_downloads": row.is_active() }));
    });

    // Download directory: portal folder picker, then `settings.update`.
    let parent_window = parent.clone();
    let row_for_picker = download_dir.clone();
    let save_dir = Rc::clone(&save);
    download_dir.connect_activated(move |_| {
        let chooser = gtk::FileDialog::builder()
            .title(tr(locale(), Msg::ChooseDownloadFolder))
            .modal(true)
            .build();
        let row = row_for_picker.clone();
        let save = Rc::clone(&save_dir);
        chooser.select_folder(
            Some(&parent_window),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                let Ok(file) = result else {
                    return;
                };
                let Some(path) = file.path() else {
                    return;
                };
                let path = path.to_string_lossy().to_string();
                row.set_subtitle(&path);
                save(json!({ "download_dir": path }));
            },
        );
    });

    website.connect_activated(|_| {
        let _ = gtk::gio::AppInfo::launch_default_for_uri(
            "https://github.com/wilkin-barban/Segmenta",
            None::<&gtk::gio::AppLaunchContext>,
        );
    });

    let status_bus = RequestBus::new();
    status_bus.spawn(&client, "system.status", json!({}));
    let status_daemon_row = daemon_row.clone();
    let status_open = Rc::clone(&open);
    let status_bus_poll = status_bus;
    gtk::glib::timeout_add_local(Duration::from_millis(150), move || {
        if !status_open.get() {
            return gtk::glib::ControlFlow::Break;
        }
        if let Some((_, result)) = status_bus_poll.take().into_iter().next() {
            let subtitle = match result {
                Ok(value) => format!(
                    "{} · {} s activo · {} conexiones · secretos: {}",
                    value
                        .get("daemon_version")
                        .and_then(|version| version.as_str())
                        .unwrap_or("?"),
                    value
                        .get("uptime_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    value
                        .get("active_connections")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    value
                        .get("secret_backend")
                        .and_then(|backend| backend.as_str())
                        .unwrap_or("?"),
                ),
                Err(err) => err.ui_message(),
            };
            status_daemon_row.set_subtitle(&subtitle);
            return gtk::glib::ControlFlow::Break;
        }
        gtk::glib::ControlFlow::Continue
    });

    dialog.present(Some(parent));
    dialog
}

/// Height of the compact page switcher at the bottom of the dialog.
///
/// Adw draws it over the content, so a page without this inset ends with its last row
/// hidden behind the bar — the QA captures showed the Navegadores steps cut in half.
const BOTTOM_SWITCHER_INSET: i32 = 72;

/// Adds a real spacer at the end of a page so its content can scroll clear of the bottom
/// switcher instead of ending behind it.
fn add_bottom_inset(page: &adw::PreferencesPage) {
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_height_request(BOTTOM_SWITCHER_INSET);
    spacer.add_css_class("prefs-bottom-inset");
    let group = adw::PreferencesGroup::new();
    group.add(&spacer);
    page.add(&group);
}

/// Split a free-form list into trimmed tokens, dropping empties and duplicates.
pub fn parse_tokens(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for token in text.split(['\n', ',', ' ']) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if !tokens.iter().any(|existing| existing == token) {
            tokens.push(token.to_string());
        }
    }
    tokens
}

/// Dialog with one multi-line editor for a token list.
fn edit_list(
    parent: &adw::PreferencesDialog,
    title: &str,
    hint: &str,
    current: &[String],
    apply: impl Fn(Vec<String>) + 'static,
) {
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(480)
        .build();
    let view = gtk::TextView::new();
    view.buffer().set_text(&current.join("\n"));
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    let scroll = gtk::ScrolledWindow::builder()
        .min_content_height(240)
        .child(&view)
        .build();
    let hint_label = gtk::Label::builder()
        .label(hint)
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    let save = gtk::Button::with_label(tr(locale(), Msg::SaveAction));
    save.add_css_class("suggested-action");
    let cancel = gtk::Button::with_label(tr(locale(), Msg::Cancel));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.append(&cancel);
    buttons.append(&save);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.append(&hint_label);
    content.append(&scroll);
    content.append(&buttons);
    dialog.set_child(Some(&content));

    let apply = std::rc::Rc::new(apply);
    let buffer = view.buffer();
    let save_dialog = dialog.clone();
    save.connect_clicked(move |_| {
        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, false).to_string();
        apply(parse_tokens(&text));
        let _ = save_dialog.close();
    });
    let cancel_dialog = dialog.clone();
    cancel.connect_clicked(move |_| {
        cancel_dialog.close();
    });
    dialog.present(Some(parent));
}

/// One browser row derived from an `extension.status` answer.
///
/// The row is plain data so the page can be asserted without a daemon: the
/// daemon owns the `state`, this layer only turns it into a sentence that says
/// what exists and what is still missing (E1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserRow {
    /// Stable daemon id (`chrome`, `firefox`, …).
    pub id: String,
    /// Human name.
    pub name: String,
    /// `chromium` or `firefox`: the family the prepare step works on.
    pub family: String,
    /// First line of `--version`, when the daemon could run it.
    pub version: Option<String>,
    /// The state the daemon reported.
    pub state: BrowserState,
    /// Full sentence the row shows. Never a bare "ready".
    pub status: String,
    /// Which of the three contract actions make sense for this row.
    pub actions: BrowserActions,
    /// Ordered list of actions that apply to this row.
    pub action_list: Vec<BrowserActionKind>,
    /// Folder `extension.prepare` left ready, when it exists.
    pub prepared_path: Option<String>,
    /// Version declared by the prepared manifest, when one is prepared.
    pub prepared_version: Option<String>,
    /// Version the package ships, as `extension.status` reports it.
    pub shipped_version: Option<String>,
    /// Whether the prepared copy is the shipped one (0.2.2).
    pub version_sync: VersionSync,
}

impl BrowserRow {
    /// The single primary action to present in the row, if any.
    pub fn primary_action(&self) -> Option<BrowserActionKind> {
        self.action_list.first().copied()
    }

    /// The secondary actions that belong in the row's menu.
    pub fn menu_actions(&self) -> &[BrowserActionKind] {
        if self.action_list.is_empty() {
            &[]
        } else {
            &self.action_list[1..]
        }
    }

    /// Full list of actions that apply.
    pub fn actions_list(&self) -> &[BrowserActionKind] {
        &self.action_list
    }
}

/// The kinds of actions that can be performed on a browser extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserActionKind {
    Prepare,
    Open,
    Reload,
    CopyPath,
}

impl BrowserActionKind {
    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            BrowserActionKind::Prepare => tr(locale, Msg::ExtensionPrepareShort),
            BrowserActionKind::Open => tr(locale, Msg::ExtensionOpenShort),
            BrowserActionKind::Reload => tr(locale, Msg::ExtensionReloadShort),
            BrowserActionKind::CopyPath => tr(locale, Msg::ExtensionCopyPath),
        }
    }

    pub fn tooltip(self, locale: Locale) -> Option<&'static str> {
        match self {
            BrowserActionKind::Prepare => Some(tr(locale, Msg::ExtensionPrepare)),
            BrowserActionKind::Open => Some(tr(locale, Msg::ExtensionOpen)),
            BrowserActionKind::Reload => Some(tr(locale, Msg::ExtensionReload)),
            BrowserActionKind::CopyPath => None,
        }
    }

    pub fn action_name(self) -> &'static str {
        match self {
            BrowserActionKind::Prepare => "prepare",
            BrowserActionKind::Open => "open",
            BrowserActionKind::Reload => "reload",
            BrowserActionKind::CopyPath => "copy-path",
        }
    }
}

/// The `state` of one browser, as `extension.status` defines it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserState {
    /// The binary lives in a snap/flatpak sandbox: the native host cannot run.
    Unsupported,
    /// No `command` on this system.
    NotInstalled,
    /// The browser is installed but neither manifest nor extension is there.
    NativeMissing,
    /// A native manifest exists; the extension does not.
    NativeReady,
    /// The browser profile shows the extension.
    ExtensionInstalled,
}

impl BrowserState {
    /// Reads the daemon `state`, falling back to the boolean fields instead of
    /// guessing readiness from a partial payload.
    fn from_status(browser: &Value) -> BrowserState {
        match browser.get("state").and_then(Value::as_str) {
            Some("unsupported") => return BrowserState::Unsupported,
            Some("not-installed") => return BrowserState::NotInstalled,
            Some("native-missing") => return BrowserState::NativeMissing,
            Some("native-ready") => return BrowserState::NativeReady,
            Some("extension-installed") => return BrowserState::ExtensionInstalled,
            _ => {}
        }
        let flag = |key: &str| browser.get(key).and_then(Value::as_bool).unwrap_or(false);
        if browser.get("unsupported").and_then(Value::as_str).is_some() {
            BrowserState::Unsupported
        } else if browser.get("command").and_then(Value::as_str).is_none() {
            BrowserState::NotInstalled
        } else if flag("extension_installed") {
            BrowserState::ExtensionInstalled
        } else if flag("manifest_present") {
            BrowserState::NativeReady
        } else {
            BrowserState::NativeMissing
        }
    }
}

/// How the prepared extension compares with the version the package ships
/// (`version_sync` of `extension.status`, 0.2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionSync {
    /// No prepared extension folder exists yet.
    NotPrepared,
    /// The prepared manifest declares the shipped version.
    Match,
    /// The prepared manifest declares another version, or cannot be compared.
    Mismatch,
    /// The daemon did not report the comparison (an older daemon).
    Unknown,
}

impl VersionSync {
    /// Reads the daemon `version_sync`; a missing field is never a warning.
    fn from_status(browser: &Value) -> VersionSync {
        match browser.get("version_sync").and_then(Value::as_str) {
            Some("not-prepared") => VersionSync::NotPrepared,
            Some("match") => VersionSync::Match,
            Some("mismatch") => VersionSync::Mismatch,
            _ => VersionSync::Unknown,
        }
    }

    /// Whether the row must warn that the loaded extension is out of sync.
    pub fn is_warning(self) -> bool {
        self == VersionSync::Mismatch
    }
}

/// Which of the three contract actions the row offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BrowserActions {
    /// `extension.prepare` for the browser family.
    pub prepare: bool,
    /// `extension.open` for this browser.
    pub open: bool,
    /// Copy the prepared folder, only when the daemon reported one.
    pub copy_path: bool,
}

/// The sentence one browser state shows.
fn browser_status_text(
    locale: Locale,
    state: BrowserState,
    unsupported: Option<&str>,
    loaded_version: Option<&str>,
) -> String {
    match state {
        BrowserState::Unsupported => tr(locale, Msg::BrowserStatusUnsupported)
            .replace("{reason}", unsupported.unwrap_or("snap/flatpak")),
        BrowserState::NotInstalled => tr(locale, Msg::BrowserStatusNotInstalled).to_string(),
        BrowserState::NativeMissing => tr(locale, Msg::BrowserStatusNoManifest).to_string(),
        BrowserState::NativeReady => tr(locale, Msg::BrowserStatusManifestOnly).to_string(),
        // The row says the version the browser is running, when the profile reports one.
        BrowserState::ExtensionInstalled => match loaded_version {
            Some(version) => tr(locale, Msg::BrowserStatusInstalled).replace("{version}", version),
            None => tr(locale, Msg::BrowserStatusInstalledUnknownVersion).to_string(),
        },
    }
}

/// Maps an `extension.status` answer to the rows the page paints.
///
/// Browsers the daemon did not find are skipped: a missing binary is not a row,
/// but an unsupported one is, because its limit is what E1 has to state.
pub fn browser_rows(locale: Locale, status: &Value) -> Vec<BrowserRow> {
    let Some(list) = status.get("browsers").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|browser| {
            let state = BrowserState::from_status(browser);
            if state == BrowserState::NotInstalled {
                return None;
            }
            let unsupported = browser.get("unsupported").and_then(Value::as_str);
            // A sandboxed binary can neither run the host nor be opened for the
            // extension page: offering either action would only fail.
            let usable = state != BrowserState::Unsupported;
            let prepared_path = browser
                .get("prepared_path")
                .and_then(Value::as_str)
                .map(str::to_string);
            let prepared_version = browser
                .get("prepared_version")
                .and_then(Value::as_str)
                .map(str::to_string);
            let shipped_version = browser
                .get("shipped_version")
                .and_then(Value::as_str)
                .map(str::to_string);
            let version_sync = VersionSync::from_status(browser);
            let loaded_version = browser
                .get("loaded_version")
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut status =
                browser_status_text(locale, state, unsupported, loaded_version.as_deref());
            // A loaded extension older than the package is the defect that made
            // Chrome keep a stale context menu: say it in the same row (0.2.2).
            if version_sync.is_warning() {
                status.push(' ');
                status.push_str(
                    &tr(locale, Msg::BrowserVersionMismatch)
                        .replace("{prepared}", prepared_version.as_deref().unwrap_or("?"))
                        .replace("{shipped}", shipped_version.as_deref().unwrap_or("?")),
                );
            }
            let action_list = if !usable {
                Vec::new()
            } else if version_sync.is_warning() {
                let mut list = vec![BrowserActionKind::Reload, BrowserActionKind::Prepare];
                if prepared_path.is_some() {
                    list.push(BrowserActionKind::CopyPath);
                }
                list
            } else {
                let mut list = vec![BrowserActionKind::Prepare, BrowserActionKind::Open];
                if prepared_path.is_some() {
                    list.push(BrowserActionKind::CopyPath);
                }
                list
            };
            Some(BrowserRow {
                id: browser
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                name: browser
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                family: browser
                    .get("family")
                    .and_then(Value::as_str)
                    .unwrap_or("chromium")
                    .to_string(),
                version: browser
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                state,
                status,
                actions: BrowserActions {
                    prepare: usable,
                    open: usable,
                    copy_path: usable && prepared_path.is_some(),
                },
                action_list,
                prepared_path,
                prepared_version,
                shipped_version,
                version_sync,
            })
        })
        .collect()
}

/// Numbered how-to for loading an unpacked (Chromium) or temporary (Firefox)
/// extension. Empty for a family the page knows nothing about.
pub fn load_steps(locale: Locale, family: &str) -> Vec<String> {
    // One list for both families: the difference is only which page you open, and that
    // is what the row's own button does.
    let _ = family;
    vec![
        tr(locale, Msg::BrowserStepPrepare).to_string(),
        tr(locale, Msg::BrowserStepOpen).to_string(),
        tr(locale, Msg::BrowserStepLoad).to_string(),
    ]
}

/// Callbacks the Browsers page needs.
///
/// Keeping them out of the widget code lets the page be built in a test with
/// plain closures instead of an IPC client.
#[derive(Clone)]
pub struct BrowserHandlers {
    /// `extension.prepare` with the browser family.
    pub prepare: Rc<dyn Fn(&str)>,
    /// `extension.open` with the browser id.
    pub open: Rc<dyn Fn(&str)>,
    /// Copy the prepared folder into the clipboard.
    pub copy_path: Rc<dyn Fn(&str)>,
    /// `extension.install-native`.
    pub install_native: Rc<dyn Fn()>,
}

/// One painted browser row and its buttons.
pub struct BrowserRowView {
    /// The data the row was painted from.
    pub data: BrowserRow,
    /// The row itself, so a repaint can remove it from the group.
    pub row: adw::ActionRow,
    /// The primary action button, when the state allows an action.
    pub primary_button: Option<gtk::Button>,
    /// Suffix menu button containing secondary actions.
    pub menu_button: Option<gtk::MenuButton>,
    /// Menu model backing the menu button.
    pub menu_model: Option<gtk::gio::Menu>,
    /// Action group handling menu activations.
    pub action_group: Option<gtk::gio::SimpleActionGroup>,
}

impl BrowserRowView {
    /// Labels exposed by items in the menu, in presentation order.
    pub fn menu_labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        if let Some(menu) = &self.menu_model {
            for i in 0..menu.n_items() {
                if let Some(val) = menu.item_attribute_value(i, "label", None) {
                    if let Some(s) = val.str() {
                        labels.push(s.to_string());
                    }
                }
            }
        }
        labels
    }

    /// Triggers a menu action directly by name (e.g. "open", "copy-path", "prepare").
    pub fn activate_menu_action(&self, name: &str) {
        if let Some(group) = &self.action_group {
            group.activate_action(name, None);
        }
    }
}

/// The whole Navegadores page.
pub struct BrowsersPage {
    /// The page to add to the dialog.
    pub page: adw::PreferencesPage,
    /// The group that holds the browser rows.
    pub group: adw::PreferencesGroup,
    /// Painted browser rows, in daemon order.
    pub rows: Vec<BrowserRowView>,
    /// Numbered step rows of the how-to.
    pub steps: Vec<adw::ActionRow>,
    /// Notes under the list: manifest is not an install, no store, no signature.
    pub hints: Vec<gtk::Label>,
}

/// Callbacks the Actualizaciones page needs (0.8.1).
#[derive(Clone)]
pub struct UpdateHandlers {
    /// `update.check_now`.
    pub check_now: Rc<dyn Fn()>,
    /// `update.skip`.
    pub skip: Rc<dyn Fn()>,
    /// Persist the automatic-check switch through `settings.update`.
    pub on_auto: Rc<dyn Fn(bool)>,
}

/// The whole Actualizaciones page: state rows, the automatic-check switch and
/// the update history, repainted from every `update.status` answer.
pub struct UpdatesPage {
    /// The page to add to the dialog.
    pub page: adw::PreferencesPage,
    /// The group that holds the state rows.
    pub state_group: adw::PreferencesGroup,
    /// Painted state rows.
    pub rows: Vec<adw::ActionRow>,
    /// The group that holds the history rows.
    pub history_group: adw::PreferencesGroup,
    /// Painted history rows.
    pub history_rows: Vec<adw::ActionRow>,
    /// The automatic-check switch.
    pub auto_check: adw::SwitchRow,
}

/// Builds the Actualizaciones page and paints `status` into it.
pub fn updates_page(
    locale: Locale,
    status: &Value,
    auto_check_initial: bool,
    handlers: UpdateHandlers,
) -> UpdatesPage {
    let page = adw::PreferencesPage::builder()
        .title(tr(locale, Msg::PrefsUpdates))
        .icon_name("system-software-update-symbolic")
        .build();
    let state_group = adw::PreferencesGroup::builder()
        .title(tr(locale, Msg::UpdateCheckNow))
        .build();
    let rows = fill_update_rows(&state_group, locale, status, &handlers);
    page.add(&state_group);

    let behaviour = adw::PreferencesGroup::new();
    let auto_check = adw::SwitchRow::builder()
        .title(tr(locale, Msg::UpdateAutoCheck))
        .subtitle(tr(locale, Msg::UpdateAutoCheckHint))
        .active(auto_check_initial)
        .build();
    {
        let on_auto = Rc::clone(&handlers.on_auto);
        auto_check.connect_notify_local(Some("active"), move |row, _| {
            on_auto(row.is_active());
        });
    }
    behaviour.add(&auto_check);
    page.add(&behaviour);

    let history_group = adw::PreferencesGroup::builder()
        .title(tr(locale, Msg::UpdateHistoryTitle))
        .build();
    let history_rows = fill_update_history(&history_group, locale, status);
    page.add(&history_group);

    UpdatesPage {
        page,
        state_group,
        rows,
        history_group,
        history_rows,
        auto_check,
    }
}

/// Paints the state rows of one `update.status` answer into `group`.
pub fn fill_update_rows(
    group: &adw::PreferencesGroup,
    locale: Locale,
    status: &Value,
    handlers: &UpdateHandlers,
) -> Vec<adw::ActionRow> {
    let mut rows = Vec::new();
    let current = status
        .get("current_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    let current_row = adw::ActionRow::builder()
        .title(tr(locale, Msg::UpdateCurrentVersion))
        .subtitle(current)
        .build();
    group.add(&current_row);
    rows.push(current_row);

    let latest = status.get("latest");
    let (latest_text, offered) = match latest.and_then(|entry| entry.get("version")) {
        Some(version) => {
            let mut text = version.as_str().unwrap_or("").to_string();
            if status.get("phase").and_then(Value::as_str) == Some("ready") {
                text = format!("{} · {}", text, tr(locale, Msg::UpdateReadyRow));
            }
            (
                text,
                status
                    .get("offered")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )
        }
        None => (tr(locale, Msg::UpdateUpToDate).to_string(), false),
    };
    let latest_row = adw::ActionRow::builder()
        .title(tr(locale, Msg::UpdateLatestVersion))
        .subtitle(latest_text)
        .build();
    group.add(&latest_row);
    rows.push(latest_row);

    let last_check_row = adw::ActionRow::builder()
        .title(tr(locale, Msg::UpdateLastCheck))
        .subtitle(crate::update_ui::format_time_ms(
            status
                .get("last_check_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ))
        .build();
    group.add(&last_check_row);
    rows.push(last_check_row);

    let check_row = adw::ActionRow::builder()
        .title(tr(locale, Msg::UpdateCheckNow))
        .build();
    let check_button = gtk::Button::builder()
        .label(tr(locale, Msg::UpdateCheckNow))
        .valign(gtk::Align::Center)
        .build();
    check_button.add_css_class("suggested-action");
    {
        let check_now = Rc::clone(&handlers.check_now);
        check_button.connect_clicked(move |_| check_now());
    }
    check_row.add_suffix(&check_button);
    group.add(&check_row);
    rows.push(check_row);

    if offered {
        if let Some(version) = latest
            .and_then(|entry| entry.get("version"))
            .and_then(Value::as_str)
        {
            let skip_row = adw::ActionRow::builder()
                .title(tr(locale, Msg::UpdateSkipVersion))
                .subtitle(version)
                .build();
            let skip_button = gtk::Button::builder()
                .label(tr(locale, Msg::UpdateSkipVersion))
                .valign(gtk::Align::Center)
                .build();
            {
                let skip = Rc::clone(&handlers.skip);
                skip_button.connect_clicked(move |_| skip());
            }
            skip_row.add_suffix(&skip_button);
            group.add(&skip_row);
            rows.push(skip_row);
        }
    }
    rows
}

/// Paints the history rows of one `update.status` answer into `group`.
pub fn fill_update_history(
    group: &adw::PreferencesGroup,
    locale: Locale,
    status: &Value,
) -> Vec<adw::ActionRow> {
    let mut rows = Vec::new();
    let history = status
        .get("history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if history.is_empty() {
        let empty = adw::ActionRow::builder()
            .title(tr(locale, Msg::UpdateHistoryEmpty))
            .build();
        group.add(&empty);
        rows.push(empty);
        return rows;
    }
    for entry in &history {
        let event = entry.get("event").and_then(Value::as_str).unwrap_or("");
        let version = entry.get("version").and_then(Value::as_str).unwrap_or("");
        let detail = entry.get("detail").and_then(Value::as_str).unwrap_or("");
        let at = crate::update_ui::format_time_ms(
            entry.get("at_ms").and_then(Value::as_u64).unwrap_or(0),
        );
        let subtitle = if detail.is_empty() {
            at
        } else {
            format!("{at} · {detail}")
        };
        let row = adw::ActionRow::builder()
            .title(format!(
                "{} — {}",
                crate::update_ui::history_event_label(locale, event),
                version
            ))
            .subtitle(subtitle)
            .build();
        group.add(&row);
        rows.push(row);
    }
    rows
}

fn hint_label(locale: Locale, msg: Msg) -> gtk::Label {
    gtk::Label::builder()
        .label(tr(locale, msg))
        .xalign(0.0)
        .wrap(true)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(6)
        .css_classes(["dim-label"])
        .build()
}

/// Paints the browser rows of one `extension.status` answer into `group`.
pub fn fill_browser_rows(
    group: &adw::PreferencesGroup,
    locale: Locale,
    status: &Value,
    handlers: &BrowserHandlers,
) -> Vec<BrowserRowView> {
    let mut views = Vec::new();
    for data in browser_rows(locale, status) {
        let row = adw::ActionRow::builder()
            .title(&data.name)
            .subtitle(&data.status)
            .build();
        // Suffix buttons leave room for the title and subtitle.
        row.set_size_request(320, -1);
        row.set_title_lines(1);
        row.set_subtitle_lines(0);
        if let Some(version) = &data.version {
            row.add_suffix(
                &gtk::Label::builder()
                    .label(version)
                    .css_classes(["dim-label"])
                    .build(),
            );
        }

        if data.version_sync.is_warning() {
            row.add_css_class("warning");
        }

        let primary_button = if let Some(primary) = data.primary_action() {
            let button = gtk::Button::with_label(primary.label(locale));
            if let Some(tooltip) = primary.tooltip(locale) {
                button.set_tooltip_text(Some(tooltip));
            }
            if primary == BrowserActionKind::Reload {
                button.add_css_class("suggested-action");
            }
            match primary {
                BrowserActionKind::Prepare => {
                    let handler = Rc::clone(&handlers.prepare);
                    let family = data.family.clone();
                    button.connect_clicked(move |_| handler(&family));
                }
                BrowserActionKind::Open | BrowserActionKind::Reload => {
                    let handler = Rc::clone(&handlers.open);
                    let browser_id = data.id.clone();
                    button.connect_clicked(move |_| handler(&browser_id));
                }
                BrowserActionKind::CopyPath => {
                    if let Some(path) = data.prepared_path.clone() {
                        let handler = Rc::clone(&handlers.copy_path);
                        button.connect_clicked(move |_| handler(&path));
                    }
                }
            }
            row.add_suffix(&button);
            Some(button)
        } else {
            None
        };

        let menu_actions = data.menu_actions();
        let (menu_button, menu_model, action_group) = if !menu_actions.is_empty() {
            let menu = gtk::gio::Menu::new();
            let action_group = gtk::gio::SimpleActionGroup::new();

            for &action_kind in menu_actions {
                let action_name = action_kind.action_name();
                menu.append(
                    Some(action_kind.label(locale)),
                    Some(&format!("row.{action_name}")),
                );
                let action = gtk::gio::SimpleAction::new(action_name, None);
                match action_kind {
                    BrowserActionKind::Prepare => {
                        let handler = Rc::clone(&handlers.prepare);
                        let family = data.family.clone();
                        action.connect_activate(move |_, _| handler(&family));
                    }
                    BrowserActionKind::Open | BrowserActionKind::Reload => {
                        let handler = Rc::clone(&handlers.open);
                        let browser_id = data.id.clone();
                        action.connect_activate(move |_, _| handler(&browser_id));
                    }
                    BrowserActionKind::CopyPath => {
                        if let Some(path) = data.prepared_path.clone() {
                            let handler = Rc::clone(&handlers.copy_path);
                            action.connect_activate(move |_, _| handler(&path));
                        }
                    }
                }
                action_group.add_action(&action);
            }

            let mb = gtk::MenuButton::new();
            mb.set_icon_name("view-more-symbolic");
            mb.set_tooltip_text(Some(tr(locale, Msg::BrowserMoreActions)));
            mb.insert_action_group("row", Some(&action_group));
            row.insert_action_group("row", Some(&action_group));
            mb.set_menu_model(Some(&menu));
            row.add_suffix(&mb);
            (Some(mb), Some(menu), Some(action_group))
        } else {
            (None, None, None)
        };

        group.add(&row);
        views.push(BrowserRowView {
            data,
            row,
            primary_button,
            menu_button,
            menu_model,
            action_group,
        });
    }
    views
}

/// Builds the Navegadores page: install row, state rows, how-to and the two
/// limits (a manifest is not an installation; there is no store and no
/// signature).
pub fn browsers_page(locale: Locale, status: &Value, handlers: BrowserHandlers) -> BrowsersPage {
    let page = adw::PreferencesPage::builder()
        .title(tr(locale, Msg::PrefsBrowsers))
        .icon_name("applications-internet-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title(tr(locale, Msg::PrefsBrowsers))
        .description(tr(locale, Msg::BrowserInstallHint))
        .build();

    let install_row = adw::ActionRow::builder()
        .title(tr(locale, Msg::InstallNative))
        .build();
    let install_button = gtk::Button::with_label(tr(locale, Msg::InstallNative));
    install_button.add_css_class("suggested-action");
    install_row.add_suffix(&install_button);
    install_row.set_activatable_widget(Some(&install_button));
    {
        let handler = Rc::clone(&handlers.install_native);
        install_button.connect_clicked(move |_| handler());
    }
    group.add(&install_row);
    let rows = fill_browser_rows(&group, locale, status, &handlers);
    page.add(&group);

    // One expander with the shortest possible instructions, instead of a manual the user
    // has to read before doing anything. The row's button is already the next step.
    let how_to = adw::PreferencesGroup::new();
    let expander = adw::ExpanderRow::builder()
        .title(tr(locale, Msg::BrowserHowTo))
        .build();
    let mut steps = Vec::new();
    for step in load_steps(locale, "chromium") {
        let row = adw::ActionRow::builder().title(step).build();
        row.set_subtitle_lines(0);
        expander.add_row(&row);
        steps.push(row);
    }
    how_to.add(&expander);
    page.add(&how_to);

    let notes = adw::PreferencesGroup::new();
    let hints = vec![hint_label(locale, Msg::ExtensionArchivesHint)];
    for hint in &hints {
        notes.add(hint);
    }
    page.add(&notes);

    BrowsersPage {
        page,
        group,
        rows,
        steps,
        hints,
    }
}

/// Antivirus section: the engine is external, so the switch, the timeout and the
/// quarantine folder are the only things the GUI owns (OpenSpec 12 §5).
pub struct AntivirusPage {
    pub page: adw::PreferencesPage,
    pub group: adw::PreferencesGroup,
    pub enabled: adw::SwitchRow,
    pub timeout: adw::SpinRow,
    pub quarantine: adw::ActionRow,
}

/// Builds the Antivirus page.
///
/// `save` receives the `settings.update` patch for one control; the caller decides how to
/// send it, so the page stays testable without a daemon.
pub fn antivirus_page(
    _parent: &adw::ApplicationWindow,
    settings: &Settings,
    save: std::rc::Rc<dyn Fn(serde_json::Value)>,
) -> AntivirusPage {
    let page = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::PrefsAntivirus))
        .icon_name("security-high-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsAntivirus))
        .description(tr(locale(), Msg::AntivirusHint))
        .build();

    let enabled = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::AntivirusEnabled))
        .subtitle(tr(locale(), Msg::AntivirusEnabledHint))
        .active(settings.antivirus_enabled)
        .build();
    {
        let save = std::rc::Rc::clone(&save);
        enabled.connect_active_notify(move |row| {
            save(serde_json::json!({ "antivirus_enabled": row.is_active() }));
        });
    }
    group.add(&enabled);

    let timeout = adw::SpinRow::with_range(1.0, 3600.0, 1.0);
    timeout.set_title(tr(locale(), Msg::AntivirusTimeout));
    timeout.set_subtitle(tr(locale(), Msg::AntivirusTimeoutHint));
    timeout.set_value(settings.antivirus_timeout_secs.clamp(1, 3600) as f64);
    {
        let save = std::rc::Rc::clone(&save);
        timeout.connect_value_notify(move |row| {
            let seconds = row.value().clamp(1.0, 3600.0) as u64;
            save(serde_json::json!({ "antivirus_timeout_secs": seconds }));
        });
    }
    group.add(&timeout);

    let quarantine = adw::ActionRow::builder()
        .title(tr(locale(), Msg::AntivirusQuarantineDir))
        .subtitle(settings.antivirus_quarantine_dir.clone())
        .activatable(true)
        .build();
    quarantine.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
    group.add(&quarantine);

    page.add(&group);
    AntivirusPage {
        page,
        group,
        enabled,
        timeout,
        quarantine,
    }
}

/// The Video page controls, exposed for tests.
pub struct VideoPage {
    /// The page widget.
    pub page: adw::PreferencesPage,
    /// The single group on the page.
    pub group: adw::PreferencesGroup,
    /// Cookies source: none, browser or file.
    pub cookies_source: adw::ComboRow,
    /// Browser yt-dlp reads cookies from.
    pub cookies_browser: adw::ComboRow,
    /// Cookies file row (shows the chosen path).
    pub cookies_file: adw::ActionRow,
    /// Subtitle mode: off, download or embed.
    pub subtitles_mode: adw::ComboRow,
    /// Subtitle language patterns.
    pub subtitles_lang: adw::EntryRow,
    /// Preferred audio language.
    pub audio_lang: adw::EntryRow,
}

/// Cookie sources in combo order; the index is the persisted token.
/// Every Debrid provider the daemon accepts, in combo order (Fase 3): the core
/// grew torbox, premiumize and megadebrid after the combo was written, and the
/// preferences only offered the first two.
const DEBRID_PROVIDERS: [&str; 6] = [
    "none",
    "realdebrid",
    "alldebrid",
    "torbox",
    "premiumize",
    "megadebrid",
];

/// Provider name for one combo position.
fn debrid_provider_at(index: u32) -> &'static str {
    DEBRID_PROVIDERS
        .get(index as usize)
        .copied()
        .unwrap_or("none")
}

const VIDEO_COOKIE_SOURCES: [&str; 3] = ["none", "browser", "file"];
/// Browsers yt-dlp can read cookies from, in combo order.
const VIDEO_COOKIE_BROWSERS: [&str; 9] = [
    "brave", "chrome", "chromium", "edge", "firefox", "opera", "safari", "vivaldi", "whale",
];
/// Subtitle modes in combo order; the index is the persisted token.
const VIDEO_SUBTITLE_MODES: [&str; 3] = ["off", "download", "embed"];

fn index_of(list: &[&str], value: &str, fallback: u32) -> u32 {
    list.iter()
        .position(|item| *item == value)
        .map(|index| index as u32)
        .unwrap_or(fallback)
}

/// The fixed categories and their display names, in classifier order.
const CATEGORY_KEYS: [(&str, Msg); 7] = [
    ("video", Msg::CategoryVideo),
    ("audio", Msg::CategoryAudio),
    ("images", Msg::CategoryImages),
    ("documents", Msg::CategoryDocuments),
    ("programs", Msg::CategoryPrograms),
    ("archives", Msg::CategoryArchives),
    ("other", Msg::CategoryOther),
];

/// One category row of the categories editor: its folder row and the button
/// that removes the mapping.
pub struct CategoryRow {
    /// Stable category key (`video`, `audio`, ...).
    pub key: &'static str,
    /// Row that shows the mapped folder (or the general-folder note).
    pub row: adw::ActionRow,
    /// Button that removes the mapping.
    pub remove: gtk::Button,
}

/// The categories editor of the Folders page (Fase 5, item 1).
pub struct CategoriesGroup {
    /// The group widget.
    pub group: adw::PreferencesGroup,
    /// The `categories_enabled` switch.
    pub enabled: adw::SwitchRow,
    /// One row per category, in [`CATEGORY_KEYS`] order.
    pub rows: Vec<CategoryRow>,
}

/// Builds the categories editor: the `categories_enabled` switch plus one row
/// per category with the portal folder picker (the same pattern as the
/// download folder) and a button that removes the mapping. Every change is
/// saved immediately through `save` as a `settings.update` patch; a category
/// without a mapping shows the general-folder note instead of a path.
pub fn categories_group(
    parent: &adw::ApplicationWindow,
    settings: &Settings,
    save: std::rc::Rc<dyn Fn(serde_json::Value)>,
) -> CategoriesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::CategoriesEnabled))
        .build();
    let enabled = adw::SwitchRow::builder()
        .title(tr(locale(), Msg::CategoriesEnabled))
        .subtitle(tr(locale(), Msg::CategoriesEnabledHint))
        .active(settings.categories_enabled)
        .build();
    group.add(&enabled);
    {
        let save = std::rc::Rc::clone(&save);
        enabled.connect_active_notify(move |row| {
            save(json!({ "categories_enabled": row.is_active() }));
        });
    }

    let dirs = std::rc::Rc::new(std::cell::RefCell::new(settings.category_dirs.clone()));
    let mut rows = Vec::new();
    for (key, msg) in CATEGORY_KEYS {
        let current = settings.category_dirs.get(key).cloned();
        let row = adw::ActionRow::builder()
            .title(tr(locale(), msg))
            .subtitle(
                current
                    .clone()
                    .unwrap_or_else(|| tr(locale(), Msg::CategoryNoFolder).to_string()),
            )
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
        let remove = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .tooltip_text(tr(locale(), Msg::SiteLoginRemove))
            .valign(gtk::Align::Center)
            .sensitive(current.is_some())
            .build();
        remove.add_css_class("flat");
        row.add_suffix(&remove);
        group.add(&row);

        {
            let save = std::rc::Rc::clone(&save);
            let dirs = std::rc::Rc::clone(&dirs);
            let row_for_remove = row.clone();
            let remove_for_state = remove.clone();
            remove.connect_clicked(move |_| {
                dirs.borrow_mut().remove(key);
                row_for_remove.set_subtitle(tr(locale(), Msg::CategoryNoFolder));
                remove_for_state.set_sensitive(false);
                save(json!({ "category_dirs": &*dirs.borrow() }));
            });
        }
        {
            let save = std::rc::Rc::clone(&save);
            let dirs = std::rc::Rc::clone(&dirs);
            let row_for_picker = row.clone();
            let remove_for_picker = remove.clone();
            let parent_window = parent.clone();
            row.connect_activated(move |_| {
                let chooser = gtk::FileDialog::builder()
                    .title(tr(locale(), Msg::ChooseCategoryFolder))
                    .modal(true)
                    .build();
                let row = row_for_picker.clone();
                let remove = remove_for_picker.clone();
                let save = std::rc::Rc::clone(&save);
                let dirs = std::rc::Rc::clone(&dirs);
                chooser.select_folder(
                    Some(&parent_window),
                    None::<&gtk::gio::Cancellable>,
                    move |result| {
                        let Ok(file) = result else {
                            return;
                        };
                        let Some(path) = file.path() else {
                            return;
                        };
                        let path = path.to_string_lossy().to_string();
                        dirs.borrow_mut().insert(key.to_string(), path.clone());
                        row.set_subtitle(&path);
                        remove.set_sensitive(true);
                        save(json!({ "category_dirs": &*dirs.borrow() }));
                    },
                );
            });
        }
        rows.push(CategoryRow { key, row, remove });
    }
    CategoriesGroup {
        group,
        enabled,
        rows,
    }
}

/// Builds the Video page (Fase 1).
///
/// `save` receives the `settings.update` patch for one control; the caller
/// decides how to send it, so the page stays testable without a daemon. Only
/// the browser name and the file path are settings: the cookie values are read
/// by yt-dlp at download time and never enter the daemon or this dialog.
pub fn video_page(
    parent: &adw::ApplicationWindow,
    settings: &Settings,
    save: std::rc::Rc<dyn Fn(serde_json::Value)>,
) -> VideoPage {
    let page = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::PrefsVideo))
        .icon_name("video-x-generic-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsVideo))
        .description(tr(locale(), Msg::VideoSectionHint))
        .build();

    let source_labels = gtk::StringList::new(&[
        tr(locale(), Msg::VideoCookiesNone),
        tr(locale(), Msg::VideoCookiesFromBrowser),
        tr(locale(), Msg::VideoCookiesFromFile),
    ]);
    let cookies_source = adw::ComboRow::builder()
        .title(tr(locale(), Msg::VideoCookiesSource))
        .subtitle(tr(locale(), Msg::VideoCookiesSourceHint))
        .model(&source_labels)
        .selected(index_of(
            &VIDEO_COOKIE_SOURCES,
            &settings.video_cookies_source,
            0,
        ))
        .build();
    group.add(&cookies_source);

    let browser_names = gtk::StringList::new(&VIDEO_COOKIE_BROWSERS);
    let cookies_browser = adw::ComboRow::builder()
        .title(tr(locale(), Msg::VideoCookiesBrowser))
        .subtitle(tr(locale(), Msg::VideoCookiesBrowserHint))
        .model(&browser_names)
        .selected(index_of(
            &VIDEO_COOKIE_BROWSERS,
            &settings.video_cookies_browser,
            2,
        ))
        .sensitive(settings.video_cookies_source == "browser")
        .build();
    group.add(&cookies_browser);

    let cookies_file = adw::ActionRow::builder()
        .title(tr(locale(), Msg::VideoCookiesFile))
        .subtitle(if settings.video_cookies_file.is_empty() {
            tr(locale(), Msg::VideoCookiesFileHint).to_string()
        } else {
            settings.video_cookies_file.clone()
        })
        .activatable(true)
        .sensitive(settings.video_cookies_source == "file")
        .build();
    cookies_file.add_suffix(&gtk::Image::from_icon_name("document-open-symbolic"));
    group.add(&cookies_file);

    let subtitle_labels = gtk::StringList::new(&[
        tr(locale(), Msg::VideoSubtitlesOff),
        tr(locale(), Msg::VideoSubtitlesDownload),
        tr(locale(), Msg::VideoSubtitlesEmbed),
    ]);
    let subtitles_mode = adw::ComboRow::builder()
        .title(tr(locale(), Msg::VideoSubtitlesMode))
        .model(&subtitle_labels)
        .selected(index_of(
            &VIDEO_SUBTITLE_MODES,
            &settings.video_subtitles_mode,
            0,
        ))
        .build();
    group.add(&subtitles_mode);

    let subtitles_lang = adw::EntryRow::builder()
        .title(tr(locale(), Msg::VideoSubtitlesLang))
        .text(&settings.video_subtitles_lang)
        .build();
    group.add(&subtitles_lang);
    group.add(&hint_label(locale(), Msg::VideoSubtitlesLangHint));

    let audio_lang = adw::EntryRow::builder()
        .title(tr(locale(), Msg::VideoAudioLang))
        .text(&settings.video_audio_lang)
        .build();
    group.add(&audio_lang);
    group.add(&hint_label(locale(), Msg::VideoAudioLangHint));

    {
        let save = std::rc::Rc::clone(&save);
        let browser_row = cookies_browser.clone();
        let file_row = cookies_file.clone();
        cookies_source.connect_selected_notify(move |row| {
            browser_row.set_sensitive(row.selected() == 1);
            file_row.set_sensitive(row.selected() == 2);
            let name = VIDEO_COOKIE_SOURCES
                .get(row.selected() as usize)
                .copied()
                .unwrap_or("none");
            save(serde_json::json!({ "video_cookies_source": name }));
        });
    }
    {
        let save = std::rc::Rc::clone(&save);
        cookies_browser.connect_selected_notify(move |row| {
            let name = VIDEO_COOKIE_BROWSERS
                .get(row.selected() as usize)
                .copied()
                .unwrap_or("chromium");
            save(serde_json::json!({ "video_cookies_browser": name }));
        });
    }
    {
        // Cookies file: portal file picker, then `settings.update` with the path.
        let parent_window = parent.clone();
        let row_for_picker = cookies_file.clone();
        let save_file = std::rc::Rc::clone(&save);
        cookies_file.connect_activated(move |_| {
            let chooser = gtk::FileDialog::builder()
                .title(tr(locale(), Msg::VideoCookiesChooseFile))
                .modal(true)
                .build();
            let row = row_for_picker.clone();
            let save = std::rc::Rc::clone(&save_file);
            chooser.open(
                Some(&parent_window),
                None::<&gtk::gio::Cancellable>,
                move |result| {
                    let Ok(file) = result else {
                        return;
                    };
                    let Some(path) = file.path() else {
                        return;
                    };
                    let path = path.to_string_lossy().to_string();
                    row.set_subtitle(&path);
                    save(serde_json::json!({ "video_cookies_file": path }));
                },
            );
        });
    }
    {
        let save = std::rc::Rc::clone(&save);
        subtitles_mode.connect_selected_notify(move |row| {
            let name = VIDEO_SUBTITLE_MODES
                .get(row.selected() as usize)
                .copied()
                .unwrap_or("off");
            save(serde_json::json!({ "video_subtitles_mode": name }));
        });
    }
    {
        let save = std::rc::Rc::clone(&save);
        subtitles_lang.connect_apply(move |row| {
            save(serde_json::json!({ "video_subtitles_lang": row.text().trim() }));
        });
    }
    {
        let save = std::rc::Rc::clone(&save);
        audio_lang.connect_apply(move |row| {
            save(serde_json::json!({ "video_audio_lang": row.text().trim() }));
        });
    }

    page.add(&group);
    VideoPage {
        page,
        group,
        cookies_source,
        cookies_browser,
        cookies_file,
        subtitles_mode,
        subtitles_lang,
        audio_lang,
    }
}

/// Sink for a JSON-RPC call the page performs: method and params.
pub type RpcCall = std::rc::Rc<dyn Fn(&str, serde_json::Value)>;

/// One stored login as the daemon reports it: never the password.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SiteLoginEntry {
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub username: String,
}

/// Site logins page: the password is write-only, so it exists only in the entry row.
pub struct SiteLoginsPage {
    pub page: adw::PreferencesPage,
    pub group: adw::PreferencesGroup,
    pub origin: adw::EntryRow,
    pub username: adw::EntryRow,
    pub password: gtk::PasswordEntry,
    pub add: gtk::Button,
    pub list: gtk::ListBox,
    pub error: gtk::Label,
    /// One remove button per listed origin, in list order.
    pub removals: std::cell::RefCell<Vec<gtk::Button>>,
}

/// Builds the Site logins page.
///
/// `call` receives the JSON-RPC method and params; the caller decides how to send them, so
/// the page stays testable without a daemon.
pub fn site_logins_page(entries: &[SiteLoginEntry], call: RpcCall) -> SiteLoginsPage {
    let page = adw::PreferencesPage::builder()
        .title(tr(locale(), Msg::PrefsSiteLogins))
        .icon_name("dialog-password-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title(tr(locale(), Msg::PrefsSiteLogins))
        .description(tr(locale(), Msg::SiteLoginsHint))
        .build();

    let origin = adw::EntryRow::builder()
        .title(tr(locale(), Msg::SiteLoginOrigin))
        .build();
    origin.set_tooltip_text(Some(tr(locale(), Msg::SiteLoginOriginHint)));
    group.add(&origin);

    let username = adw::EntryRow::builder()
        .title(tr(locale(), Msg::SiteLoginUsername))
        .build();
    group.add(&username);

    let password = gtk::PasswordEntry::builder()
        .show_peek_icon(false)
        .placeholder_text(tr(locale(), Msg::SiteLoginPassword))
        .build();
    let password_row = adw::ActionRow::builder()
        .title(tr(locale(), Msg::SiteLoginPassword))
        .build();
    password_row.add_suffix(&password);
    group.add(&password_row);

    let add = gtk::Button::with_label(tr(locale(), Msg::SiteLoginAdd));
    add.add_css_class("suggested-action");
    let actions = adw::ActionRow::builder().build();
    actions.add_suffix(&add);
    group.add(&actions);

    let error = gtk::Label::new(None);
    error.add_css_class("error");
    error.set_visible(false);
    error.set_wrap(true);
    let error_row = adw::ActionRow::builder().build();
    error_row.add_suffix(&error);
    group.add(&error_row);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let removals = render_site_login_rows(&list, entries, std::rc::Rc::clone(&call));
    let list_row = adw::ActionRow::builder().build();
    list_row.add_suffix(&list);
    group.add(&list_row);
    page.add(&group);

    {
        let call = std::rc::Rc::clone(&call);
        let origin_row = origin.clone();
        let user_row = username.clone();
        let secret = password.clone();
        let error_label = error.clone();
        add.connect_clicked(move |_| {
            let params = serde_json::json!({
                "origin": origin_row.text().trim().to_string(),
                "username": user_row.text().trim().to_string(),
                "password": secret.text().to_string(),
            });
            if params["origin"].as_str().unwrap_or_default().is_empty()
                || params["username"].as_str().unwrap_or_default().is_empty()
                || params["password"].as_str().unwrap_or_default().is_empty()
            {
                error_label.set_text(tr(locale(), Msg::SiteLoginOrigin));
                error_label.set_visible(true);
                return;
            }
            call("site_login.set", params);
            // The password is never echoed back nor kept after it is sent.
            secret.set_text("");
        });
    }

    SiteLoginsPage {
        page,
        group,
        origin,
        username,
        password,
        add,
        list,
        error,
        removals: std::cell::RefCell::new(removals),
    }
}

impl SiteLoginsPage {
    /// Replace the listed origins, keeping the same call sink.
    pub fn set_entries(&self, entries: &[SiteLoginEntry], call: RpcCall) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        *self.removals.borrow_mut() = render_site_login_rows(&self.list, entries, call);
    }
}

/// Fill the list box with one row per origin and return the remove buttons.
fn render_site_login_rows(
    list: &gtk::ListBox,
    entries: &[SiteLoginEntry],
    call: RpcCall,
) -> Vec<gtk::Button> {
    let mut removals = Vec::new();
    for entry in entries {
        let row = adw::ActionRow::builder()
            .title(entry.origin.clone())
            .subtitle(site_login_subtitle(entry))
            .build();
        let remove = gtk::Button::with_label(tr(locale(), Msg::SiteLoginRemove));
        remove.add_css_class("destructive-action");
        let target = entry.origin.clone();
        let call = std::rc::Rc::clone(&call);
        remove.connect_clicked(move |_| {
            call(
                "site_login.remove",
                serde_json::json!({ "origin": target.clone() }),
            );
        });
        row.add_suffix(&remove);
        removals.push(remove);
        list.append(&row);
    }
    if entries.is_empty() {
        let empty = adw::ActionRow::builder()
            .title(tr(locale(), Msg::SiteLoginsEmpty))
            .build();
        list.append(&empty);
    }
    removals
}

/// Parse a `site_login.list` answer into the page model, ignoring a password field even
/// if a broken daemon ever sent one.
pub fn site_login_entries(value: &serde_json::Value) -> Vec<SiteLoginEntry> {
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| serde_json::from_value::<SiteLoginEntry>(row.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Load the stored logins and repaint the list from the main loop.
///
/// The daemon call runs on a worker thread; GTK is only touched by the timeout, which also
/// gives up as soon as the widget is gone.
pub fn load_site_logins(list: &gtk::ListBox, client: Arc<dyn Client>, call: RpcCall) {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = client.request("site_login.list", serde_json::json!({}));
        let _ = sender.send(answer);
    });
    let weak = list.downgrade();
    crate::glib::timeout_add_local(std::time::Duration::from_millis(50), move || match receiver
        .try_recv()
    {
        Ok(Ok(value)) => {
            if let Some(list) = weak.upgrade() {
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                render_site_login_rows(
                    &list,
                    &site_login_entries(&value),
                    std::rc::Rc::clone(&call),
                );
            }
            crate::glib::ControlFlow::Break
        }
        Ok(Err(_)) => crate::glib::ControlFlow::Break,
        Err(std::sync::mpsc::TryRecvError::Empty) => crate::glib::ControlFlow::Continue,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => crate::glib::ControlFlow::Break,
    });
}

/// Subtitle of a stored login: the user name, plus the legacy warning when the daemon
/// reports a row that still has no origin.
fn site_login_subtitle(entry: &SiteLoginEntry) -> String {
    if entry.origin.trim().is_empty() {
        return tr(locale(), Msg::SiteLoginLegacyNoOrigin).to_string();
    }
    entry.username.clone()
}

/// Settings for the encrypted DNS resolver.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct DnsSettings {
    #[serde(default = "default_dns_mode")]
    pub dns_mode: String,
    #[serde(default = "default_dns_provider")]
    pub dns_provider: String,
    #[serde(default)]
    pub dns_custom_url: String,
}

fn default_dns_mode() -> String {
    "system".to_string()
}

fn default_dns_provider() -> String {
    "cloudflare".to_string()
}

impl Default for DnsSettings {
    fn default() -> Self {
        Self {
            dns_mode: default_dns_mode(),
            dns_provider: default_dns_provider(),
            dns_custom_url: String::new(),
        }
    }
}

impl DnsSettings {
    pub fn from_value(value: &serde_json::Value) -> Self {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }
}

/// DNS preferences page (Hito 1 S3, T4, T8).
pub struct DnsPage {
    pub page: adw::PreferencesPage,
    pub group: adw::PreferencesGroup,
    pub mode: adw::ComboRow,
    pub provider: adw::ComboRow,
    pub custom_url: adw::EntryRow,
    pub dot_note: adw::ActionRow,
    loading: std::rc::Rc<std::cell::Cell<bool>>,
}

impl DnsPage {
    pub fn dot_note(&self) -> &adw::ActionRow {
        &self.dot_note
    }

    pub fn dot_warning(&self) -> &adw::ActionRow {
        &self.dot_note
    }
}

/// Builds the DNS configuration page.
///
/// `save` receives the `settings.update` patch for one control.
pub fn dns_page(settings: &DnsSettings, save: std::rc::Rc<dyn Fn(serde_json::Value)>) -> DnsPage {
    let page = adw::PreferencesPage::builder()
        .title("DNS")
        .icon_name("network-workgroup-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("DNS cifrado")
        .description("Resolución de nombres mediante DNS sobre HTTPS o TLS")
        .build();

    let modes = gtk::StringList::new(&["system", "doh", "dot"]);
    let current_mode = match settings.dns_mode.as_str() {
        "doh" => 1,
        "dot" => 2,
        _ => 0,
    };
    let mode = adw::ComboRow::builder()
        .title("Modo de DNS")
        .model(&modes)
        .selected(current_mode)
        .build();
    group.add(&mode);

    let providers = gtk::StringList::new(&["cloudflare", "quad9", "google"]);
    let current_provider = match settings.dns_provider.as_str() {
        "quad9" => 1,
        "google" => 2,
        _ => 0,
    };
    let provider = adw::ComboRow::builder()
        .title("Proveedor DoH")
        .subtitle("Proveedor conocido para consultas DoH")
        .model(&providers)
        .selected(current_provider)
        .sensitive(current_mode == 1)
        .build();
    group.add(&provider);

    let custom_url = adw::EntryRow::builder()
        .title("URL personalizada DoH")
        .text(&settings.dns_custom_url)
        .build();
    group.add(&custom_url);

    let dot_note = adw::ActionRow::builder()
        .title("DoT no está disponible en esta compilación")
        .subtitle("Esta versión no incluye el cliente TLS necesario para resolver DNS sobre TLS. Use DoH o el DNS del sistema.")
        .visible(current_mode == 2)
        .build();
    dot_note.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
    dot_note.add_css_class("warning");
    group.add(&dot_note);

    page.add(&group);

    let loading = std::rc::Rc::new(std::cell::Cell::new(false));

    {
        let save = std::rc::Rc::clone(&save);
        let provider_row = provider.clone();
        let dot_row = dot_note.clone();
        let loading = std::rc::Rc::clone(&loading);
        mode.connect_selected_notify(move |row| {
            let is_doh = row.selected() == 1;
            let is_dot = row.selected() == 2;
            provider_row.set_sensitive(is_doh);
            dot_row.set_visible(is_dot);
            if loading.get() {
                return;
            }
            let name = match row.selected() {
                1 => "doh",
                2 => "dot",
                _ => "system",
            };
            save(serde_json::json!({ "dns_mode": name }));
        });
    }

    {
        let save = std::rc::Rc::clone(&save);
        let loading = std::rc::Rc::clone(&loading);
        provider.connect_selected_notify(move |row| {
            if loading.get() {
                return;
            }
            let name = match row.selected() {
                1 => "quad9",
                2 => "google",
                _ => "cloudflare",
            };
            save(serde_json::json!({ "dns_provider": name }));
        });
    }

    {
        let save = std::rc::Rc::clone(&save);
        let loading = std::rc::Rc::clone(&loading);
        custom_url.connect_apply(move |row| {
            if loading.get() {
                return;
            }
            save(serde_json::json!({ "dns_custom_url": row.text().trim() }));
        });
    }

    DnsPage {
        page,
        group,
        mode,
        provider,
        custom_url,
        dot_note,
        loading,
    }
}

/// Load the DNS settings from `settings.get` and paint the controls from the main loop.
pub fn load_dns_settings(dns: &DnsPage, client: Arc<dyn Client>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = client.request("settings.get", serde_json::json!({}));
        let _ = sender.send(answer);
    });
    let mode_row = dns.mode.downgrade();
    let provider_row = dns.provider.downgrade();
    let custom_url_row = dns.custom_url.downgrade();
    let dot_note = dns.dot_note.downgrade();
    let loading = std::rc::Rc::clone(&dns.loading);
    crate::glib::timeout_add_local(std::time::Duration::from_millis(50), move || match receiver
        .try_recv()
    {
        Ok(Ok(value)) => {
            let dns_settings = DnsSettings::from_value(&value);
            if let (Some(mode_w), Some(prov_w), Some(url_w), Some(dot_w)) = (
                mode_row.upgrade(),
                provider_row.upgrade(),
                custom_url_row.upgrade(),
                dot_note.upgrade(),
            ) {
                loading.set(true);
                let mode_idx = match dns_settings.dns_mode.as_str() {
                    "doh" => 1,
                    "dot" => 2,
                    _ => 0,
                };
                mode_w.set_selected(mode_idx);
                let prov_idx = match dns_settings.dns_provider.as_str() {
                    "quad9" => 1,
                    "google" => 2,
                    _ => 0,
                };
                prov_w.set_selected(prov_idx);
                prov_w.set_sensitive(mode_idx == 1);
                url_w.set_text(&dns_settings.dns_custom_url);
                dot_w.set_visible(mode_idx == 2);
                loading.set(false);
            }
            crate::glib::ControlFlow::Break
        }
        Ok(Err(_)) => crate::glib::ControlFlow::Break,
        Err(std::sync::mpsc::TryRecvError::Empty) => crate::glib::ControlFlow::Continue,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => crate::glib::ControlFlow::Break,
    });
}

/// One stored site rule as reported by the daemon.
///
/// Headers live in the secret store and are never exposed here or rendered in the GUI.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SiteRuleEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub domain_pattern: String,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub max_connections: Option<i64>,
}

/// Site rules page (S4, T5, T8): per-domain overrides for user agent and connection limits.
///
/// Sensitive headers live in the secret store and are never displayed or edited here.
pub struct SiteRulesPage {
    pub page: adw::PreferencesPage,
    pub group: adw::PreferencesGroup,
    pub domain_pattern: adw::EntryRow,
    pub user_agent: adw::EntryRow,
    pub max_connections: adw::SpinRow,
    pub add: gtk::Button,
    pub list: gtk::ListBox,
    pub error: gtk::Label,
    pub removals: std::cell::RefCell<Vec<gtk::Button>>,
}

impl SiteRulesPage {
    /// Replace the listed rules, keeping the same call sink.
    pub fn set_entries(&self, entries: &[SiteRuleEntry], call: RpcCall) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        *self.removals.borrow_mut() = render_site_rule_rows(&self.list, entries, call);
    }
}

/// Builds the Site rules page.
///
/// `call` receives the JSON-RPC method and params; the caller decides how to send them, so
/// the page stays testable without a daemon.
pub fn site_rules_page(entries: &[SiteRuleEntry], call: RpcCall) -> SiteRulesPage {
    let page = adw::PreferencesPage::builder()
        .title("Reglas de sitios")
        .icon_name("network-server-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Reglas por sitio")
        .description("Configuración personalizada de agente de usuario y conexiones por dominio")
        .build();

    let domain_pattern = adw::EntryRow::builder().title("Patrón de dominio").build();
    domain_pattern.set_tooltip_text(Some("ej. example.com o *.example.com"));
    group.add(&domain_pattern);

    let user_agent = adw::EntryRow::builder()
        .title("Agente de usuario (opcional)")
        .build();
    group.add(&user_agent);

    let max_connections = adw::SpinRow::with_range(0.0, 128.0, 1.0);
    max_connections.set_title("Tope de conexiones");
    max_connections.set_subtitle("0 para usar el ajuste global (máximo 128)");
    max_connections.set_value(0.0);
    group.add(&max_connections);

    let add = gtk::Button::with_label("Añadir regla");
    add.add_css_class("suggested-action");
    let actions = adw::ActionRow::builder().build();
    actions.add_suffix(&add);
    group.add(&actions);

    let error = gtk::Label::new(None);
    error.add_css_class("error");
    error.set_visible(false);
    error.set_wrap(true);
    let error_row = adw::ActionRow::builder().build();
    error_row.add_suffix(&error);
    group.add(&error_row);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let removals = render_site_rule_rows(&list, entries, std::rc::Rc::clone(&call));
    let list_row = adw::ActionRow::builder().build();
    list_row.add_suffix(&list);
    group.add(&list_row);
    page.add(&group);

    {
        let call = std::rc::Rc::clone(&call);
        let domain_row = domain_pattern.clone();
        let ua_row = user_agent.clone();
        let conns_row = max_connections.clone();
        let error_label = error.clone();
        add.connect_clicked(move |_| {
            let pattern = domain_row.text().trim().to_string();
            if pattern.is_empty() {
                error_label.set_text("El patrón de dominio es obligatorio");
                error_label.set_visible(true);
                return;
            }
            error_label.set_visible(false);
            let ua_text = ua_row.text().trim().to_string();
            let ua = if ua_text.is_empty() {
                None
            } else {
                Some(ua_text)
            };
            let val = conns_row.value().round() as i64;
            let conns = if val > 0 { Some(val) } else { None };

            let mut params = serde_json::json!({
                "domain_pattern": pattern,
            });
            if let Some(u) = ua {
                params["user_agent"] = serde_json::Value::String(u);
            }
            if let Some(c) = conns {
                params["max_connections"] = serde_json::Value::Number(c.into());
            }

            call("site_rule.upsert", params);
            domain_row.set_text("");
            ua_row.set_text("");
            conns_row.set_value(0.0);
        });
    }

    SiteRulesPage {
        page,
        group,
        domain_pattern,
        user_agent,
        max_connections,
        add,
        list,
        error,
        removals: std::cell::RefCell::new(removals),
    }
}

/// Fill the list box with one row per site rule and return the remove buttons.
fn render_site_rule_rows(
    list: &gtk::ListBox,
    entries: &[SiteRuleEntry],
    call: RpcCall,
) -> Vec<gtk::Button> {
    let mut removals = Vec::new();
    for entry in entries {
        let row = adw::ActionRow::builder()
            .title(entry.domain_pattern.clone())
            .subtitle(site_rule_subtitle(entry))
            .build();
        let remove = gtk::Button::with_label("Eliminar");
        remove.add_css_class("destructive-action");
        let id = entry.id.clone();
        let call = std::rc::Rc::clone(&call);
        remove.connect_clicked(move |_| {
            call("site_rule.remove", serde_json::json!({ "id": id.clone() }));
        });
        row.add_suffix(&remove);
        removals.push(remove);
        list.append(&row);
    }
    if entries.is_empty() {
        let empty = adw::ActionRow::builder()
            .title("No hay reglas de sitios configuradas")
            .build();
        list.append(&empty);
    }
    removals
}

/// Subtitle for a site rule row: lists user agent and connection cap, never any header or secret.
fn site_rule_subtitle(entry: &SiteRuleEntry) -> String {
    let mut parts = Vec::new();
    if let Some(ua) = &entry.user_agent {
        if !ua.trim().is_empty() {
            parts.push(format!("Agente: {ua}"));
        }
    }
    if let Some(max_conn) = entry.max_connections {
        if max_conn > 0 {
            parts.push(format!("Conexiones: {max_conn}"));
        }
    }
    if parts.is_empty() {
        "Ajustes predeterminados".to_string()
    } else {
        parts.join(" • ")
    }
}

/// Parse a `site_rule.list` answer into the page model, ignoring headers or aliases if present.
pub fn site_rule_entries(value: &serde_json::Value) -> Vec<SiteRuleEntry> {
    let array = value
        .as_array()
        .or_else(|| value.get("rules").and_then(|v| v.as_array()))
        .or_else(|| value.get("site_rules").and_then(|v| v.as_array()));
    array
        .map(|rows| {
            rows.iter()
                .filter_map(|row| serde_json::from_value::<SiteRuleEntry>(row.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Load the stored site rules and repaint the list from the main loop.
pub fn load_site_rules(list: &gtk::ListBox, client: Arc<dyn Client>, call: RpcCall) {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // One name, the one the daemon implements: a silent fallback to a second name
        // would leave the page empty and the error unreadable.
        let answer = client.request("site_rule.list", serde_json::json!({}));
        let _ = sender.send(answer);
    });
    let weak = list.downgrade();
    crate::glib::timeout_add_local(std::time::Duration::from_millis(50), move || match receiver
        .try_recv()
    {
        Ok(Ok(value)) => {
            if let Some(list) = weak.upgrade() {
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                render_site_rule_rows(&list, &site_rule_entries(&value), std::rc::Rc::clone(&call));
            }
            crate::glib::ControlFlow::Break
        }
        Ok(Err(_)) => crate::glib::ControlFlow::Break,
        Err(std::sync::mpsc::TryRecvError::Empty) => crate::glib::ControlFlow::Continue,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => crate::glib::ControlFlow::Break,
    });
}

#[cfg(test)]
mod tests {
    use super::{debrid_provider_at, parse_tokens, DEBRID_PROVIDERS};

    #[test]
    fn the_debrid_combo_offers_every_provider_the_daemon_accepts() {
        // The core grew torbox, premiumize and megadebrid after the combo was
        // written with two providers (Fase 3): the list is the daemon's five.
        assert_eq!(
            DEBRID_PROVIDERS,
            [
                "none",
                "realdebrid",
                "alldebrid",
                "torbox",
                "premiumize",
                "megadebrid"
            ]
        );
        assert_eq!(debrid_provider_at(0), "none");
        assert_eq!(debrid_provider_at(3), "torbox");
        assert_eq!(debrid_provider_at(5), "megadebrid");
        assert_eq!(debrid_provider_at(99), "none");
    }

    #[test]
    fn tokens_split_on_commas_spaces_and_newlines() {
        assert_eq!(
            parse_tokens("mp4, PDF\nr0*  mp4"),
            vec!["mp4".to_string(), "PDF".to_string(), "r0*".to_string()]
        );
        assert!(parse_tokens("  \n , ").is_empty());
    }
}
