//! WordCraft's small host adapter for the reusable Craft assistant.

use craft_assistant_ui::assistant::{Action, State};
use serde_json::{Value, json};

use crate::WordApp;

#[cfg(not(target_arch = "wasm32"))]
mod host;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
mod remote;

#[derive(Default)]
pub struct Assistant {
    pub open: bool,
    pub widget: State,
    pub enabled: bool,
    pub(crate) dispatching: bool,
    pub(crate) requested_dialog: bool,
    /// A file chooser opened for the assistant has not answered yet.
    #[cfg(not(target_arch = "wasm32"))]
    choosing: bool,
    #[cfg(not(target_arch = "wasm32"))]
    native: native::Native,
    #[cfg(not(target_arch = "wasm32"))]
    remote: remote::Remote,
}

impl Drop for Assistant {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.native.cancel();
        #[cfg(not(target_arch = "wasm32"))]
        self.remote.cancel();
    }
}

impl WordApp {
    /// Attaches the independently installed assistant and leaves app updates to the managed launcher.
    /// Desktop entry points call this once before startup update checks.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn enable_shared_assistant(&mut self) {
        self.assistant.native.cancel();
        self.assistant.remote.enabled = true;
        self.assistant.enabled = true;
        self.assistant.widget.available = true;
        self.disable_updates();
    }
}

/// App updates must preserve chat handoff, document-tool dispatch and unsaved assistant work.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn can_restart_for_update(app: &WordApp) -> bool {
    if app.assistant.dispatching || app.assistant.choosing {
        return false;
    }
    if app.assistant.remote.enabled {
        return app.assistant.remote.restart_safe();
    }
    let widget = &app.assistant.widget;
    !widget.busy && !widget.settings.busy && widget.draft.is_empty() && !widget.settings.has_unsaved_edits() && app.assistant.native.restart_safe()
}

pub(crate) fn owns_keyboard(app: &WordApp) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.assistant.remote.enabled && app.assistant.remote.owns_keyboard()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        false
    }
}

/// Ask for files to give the assistant. Their answer arrives in [`files_chosen`], on a later frame
/// when the system's dialog shows.
#[cfg(not(target_arch = "wasm32"))]
fn choose_files(app: &mut WordApp) -> Result<(), String> {
    if app.assistant.choosing || app.file_dialog_open() {
        return Err("Finish the open file chooser first.".into());
    }
    app.assistant.choosing = true;
    match app.pick_assistant_files() {
        crate::file_dialogs::Asked::Busy => {
            app.assistant.choosing = false;
            Err("Finish the open file chooser first.".into())
        }
        crate::file_dialogs::Asked::Pending => Ok(()),
        crate::file_dialogs::Asked::Done(result) => result.map(|_| ()),
    }
}

/// The files the person picked for the assistant; none when they cancelled.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn files_chosen(app: &mut WordApp, paths: Vec<String>) -> Result<Value, String> {
    app.assistant.choosing = false;
    let mut added = 0_usize;
    let mut failed = None;
    for path in paths {
        match action(app, Action::AddFile(path)) {
            Ok(()) => added += 1,
            Err(error) => failed = Some(error),
        }
    }
    // The panel shows what it could not add; the files it could are kept.
    if failed.is_some() {
        app.assistant.widget.error = failed;
    }
    Ok(json!({"added": added}))
}

pub fn commands() -> Vec<Value> {
    vec![
        json!({"id":"ui.assistant","label":"Assistant","location":"Title bar › Assistant","params":"value?: bool","enabled":true}),
        json!({"id":"ui.assistant.send","label":"Send assistant prompt","location":"Agents","params":"text: string; files?: array of exact paths","enabled":cfg!(not(target_arch="wasm32"))}),
        json!({"id":"ui.assistant.newChat","label":"New assistant chat","location":"Agents","params":"{}","enabled":cfg!(not(target_arch="wasm32"))}),
        json!({"id":"ui.assistant.stop","label":"Stop assistant","location":"Agents","params":"{}","enabled":true}),
        json!({"id":"ui.assistant.status","label":"Assistant status","location":"Agents","params":"{}","enabled":true}),
        json!({"id":"ui.assistant.updateCheck","label":"Check shared assistant updates","location":"Agents","params":"{}","enabled":cfg!(not(target_arch="wasm32"))}),
        json!({"id":"ui.assistant.updateInstall","label":"Install offered shared assistant update","location":"Agents","params":"{}","enabled":cfg!(not(target_arch="wasm32"))}),
        json!({"id":"ui.assistant.updateStatus","label":"Shared assistant update status","location":"Agents","params":"{}","enabled":cfg!(not(target_arch="wasm32"))}),
        json!({"id":"ui.assistant.reloadComponent","label":"Reload shared assistant component","location":"Agents","params":"{}","enabled":cfg!(not(target_arch="wasm32"))}),
    ]
}

pub(crate) fn command(app: &mut WordApp, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if !id.starts_with("ui.assistant") {
        return None;
    }
    if matches!(id, "ui.assistant.updateCheck" | "ui.assistant.updateInstall" | "ui.assistant.updateStatus" | "ui.assistant.reloadComponent") {
        if !params.as_object().is_some_and(serde_json::Map::is_empty) {
            return Some(Err("This assistant service command takes an empty parameter object.".into()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        return Some(remote::service_command(app, id));
        #[cfg(target_arch = "wasm32")]
        return Some(Err("The shared assistant is available in the desktop app.".into()));
    }
    let result = match id {
        "ui.assistant" => {
            app.assistant.open = params.get("value").and_then(Value::as_bool).unwrap_or(!app.assistant.open);
            ensure_loaded(app);
            Ok(json!({"open":app.assistant.open}))
        }
        "ui.assistant.send" => {
            let Some(text) = params.get("text").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
                return Some(Err("give a nonempty text prompt".into()));
            };
            if let Some(files) = params.get("files") {
                let Some(files) = files.as_array().filter(|files| files.len() <= 32) else {
                    return Some(Err("files must contain at most 32 exact file paths".into()));
                };
                let Some(files) = files.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>() else {
                    return Some(Err("file paths must be strings".into()));
                };
                app.assistant.widget.authorized_files = files;
            }
            app.assistant.open = true;
            action(app, Action::Send(text.into())).map(|()| json!({"started":true}))
        }
        "ui.assistant.newChat" => action(app, Action::NewChat).map(|()| json!({"started":true})),
        "ui.assistant.stop" => action(app, Action::Stop).map(|()| json!({"stopped":true})),
        "ui.assistant.status" => Ok(
            json!({"open":app.assistant.open,"busy":app.assistant.widget.busy,"available":app.assistant.enabled,"settingsBusy":app.assistant.widget.settings.busy,"chatId":app.assistant.widget.active_chat,"model":app.assistant.widget.chat_route,"chatModel":app.assistant.widget.chat_route,"controlModel":app.assistant.widget.chat_route,"status":app.assistant.widget.status,"error":app.assistant.widget.error}),
        ),
        _ => Err("unknown assistant command".into()),
    };
    Some(result)
}

pub fn pane(app: &mut WordApp, ui: &mut egui::Ui) {
    // The pane scrolls, so its room has no end; the panel takes what the pane shows and scrolls its own messages.
    let bottom = ui.clip_rect().max.y;
    show_once(app, ui, "assistant_height", |room| room.max.y = room.max.y.min(bottom).max(room.min.y), pane_body);
}

/// Draws a panel in the room `fit` leaves it. The framework runs a body once to measure it and once to show it, under
/// the same ids. The panel handles input and talks to its helper as it draws, so it runs only to be shown; the measure
/// gets the height it last had.
fn show_once(
    app: &mut WordApp,
    ui: &mut egui::Ui,
    key: &'static str,
    fit: impl FnOnce(&mut egui::Rect),
    draw: impl FnOnce(&mut WordApp, &mut egui::Ui),
) {
    let height = app.window_id(key);
    let last = ui.data(|data| data.get_temp::<f32>(height));
    if ui.is_sizing_pass() {
        ui.allocate_space(egui::vec2(ui.available_width(), last.unwrap_or_default()));
        return;
    }
    let mut room = ui.available_rect_before_wrap();
    fit(&mut room);
    ui.scope_builder(egui::UiBuilder::new().max_rect(room), |ui| draw(app, ui));
    let shown = room.height();
    ui.data_mut(|data| data.insert_temp(height, shown));
    if last.is_none_or(|last| (last - shown).abs() > 0.5) {
        ui.ctx().request_repaint();
    }
}

fn pane_body(app: &mut WordApp, ui: &mut egui::Ui) {
    #[cfg(not(target_arch = "wasm32"))]
    if app.assistant.remote.enabled {
        remote::show(app, ui, false);
        return;
    }
    ensure_loaded(app);
    if !app.assistant.widget.busy {
        app.assistant.widget.target_label = app.title_stem();
    }
    let id = app.window_id("assistant");
    let actions = craft_assistant_ui::assistant::show(ui, id, &mut app.assistant.widget, |text| tl!(text).into());
    apply_actions(app, actions);
}

/// The height of the assistant's settings on the Agents page, which scrolls; longer settings scroll inside it.
const SETTINGS_HEIGHT: f32 = 480.0;

pub fn settings(app: &mut WordApp, ui: &mut egui::Ui) {
    show_once(app, ui, "assistant_settings_height", |room| room.max.y = room.min.y + SETTINGS_HEIGHT, settings_body);
}

fn settings_body(app: &mut WordApp, ui: &mut egui::Ui) {
    #[cfg(not(target_arch = "wasm32"))]
    if app.assistant.remote.enabled {
        remote::show(app, ui, true);
        return;
    }
    ensure_loaded(app);
    if !app.assistant.enabled {
        ui.label(tl!("The assistant is available in the desktop app."));
        return;
    }
    let id = app.window_id("assistant_settings");
    let settings = &mut app.assistant.widget.settings;
    let actions =
        egui::ScrollArea::vertical().show(ui, |ui| craft_assistant_ui::assistant::settings(ui, id, settings, |text| tl!(text).into())).inner;
    apply_actions(app, actions);
}

fn apply_actions(app: &mut WordApp, actions: Vec<Action>) {
    for requested in actions {
        if let Err(error) = action(app, requested) {
            app.assistant.widget.error = Some(error.clone());
            app.assistant.widget.settings.error = Some(error);
        }
    }
}

fn ensure_loaded(app: &mut WordApp) {
    #[cfg(not(target_arch = "wasm32"))]
    if app.assistant.remote.enabled {
        remote::ensure_loaded(app);
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    native::ensure_loaded(app);
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

fn action(app: &mut WordApp, action: Action) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if app.assistant.remote.enabled {
        return remote::action(app, action);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::action(app, action)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, action);
        Err("The assistant is available in the desktop app.".into())
    }
}

pub(crate) fn poll(app: &mut WordApp, ctx: &egui::Context) {
    #[cfg(not(target_arch = "wasm32"))]
    if app.assistant.remote.enabled {
        remote::poll(app, ctx);
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    native::poll(app, ctx);
    #[cfg(target_arch = "wasm32")]
    let _ = (app, ctx);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod shared_component_commands {
    use super::*;
    #[test]
    fn update_controls_require_activation_and_report_status_without_starting_a_helper() {
        let mut app = WordApp::new(wordcraft_engine::Session::new(wordcraft_doc::Document::new()), Default::default());
        for id in ["ui.assistant.updateCheck", "ui.assistant.updateInstall", "ui.assistant.reloadComponent"] {
            assert!(command(&mut app, id, &json!({})).unwrap().is_err());
        }
        app.enable_shared_assistant();
        assert!(app.assistant.remote.enabled);
        assert!(command(&mut app, "ui.assistant.updateStatus", &json!({})).unwrap().is_ok());
        assert!(command(&mut app, "ui.assistant.updateStatus", &json!({"source":"untrusted"})).unwrap().is_err());
        assert!(command(&mut app, "ui.assistant.updateCheck", &json!({})).unwrap().unwrap_err().contains("active app window"));
    }

    /// The picked files all reach the prompt, and a cancelled chooser leaves nothing pending.
    #[test]
    fn every_chosen_file_is_added_and_a_cancelled_chooser_frees_the_next() {
        let dir = std::env::temp_dir().join(format!("wordcraft-assistant-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<String> = ["one.txt", "two.txt"]
            .iter()
            .map(|name| {
                let path = dir.join(name);
                std::fs::write(&path, "context").unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect();
        let mut app = WordApp::new(wordcraft_engine::Session::new(wordcraft_doc::Document::new()), Default::default());
        native::enable_without_profile(&mut app);
        app.assistant.choosing = true;
        assert!(!can_restart_for_update(&app), "an open chooser holds an update");
        files_chosen(&mut app, vec![]).unwrap();
        assert!(can_restart_for_update(&app));
        assert!(app.assistant.widget.authorized_files.is_empty());
        app.assistant.choosing = true;
        files_chosen(&mut app, paths.clone()).unwrap();
        assert_eq!(app.assistant.widget.authorized_files.len(), paths.len(), "{:?}", app.assistant.widget.error);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
