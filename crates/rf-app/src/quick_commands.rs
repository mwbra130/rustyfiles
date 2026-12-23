//! Pinned commands and the Windows program launch shared by the toolbar and file drops.

use std::path::{Path, PathBuf};

use gpui::*;
use rf_ui::dialog::{Colors, Dialog, Form};
use rf_ui::input::InputState;
use rf_ui::{h_flex, v_flex, tokens::{space, typography}};
use crate::i18n::tx;
use crate::program_launch::{Arg, accepts_program, launch, launch_error, split_arguments};
use crate::settings::{self, Settings};

pub use rf_settings::quick_command::QuickCommand;
use rf_settings::quick_command::expand_path;

/// The program's arguments for this run (folder and selection put in).
fn program_arguments(command: &QuickCommand, folder: Option<&Path>, selected: &[PathBuf]) -> anyhow::Result<Vec<Arg>> {
    let mut arguments = Vec::new();
    for token in split_arguments(&command.arguments)? {
        match token.to_str() {
            Some("{folder}") => {
                arguments.push(Arg::Path(folder.ok_or_else(|| anyhow::anyhow!("{}", tx("Önce bir klasör açın.", "Open a folder first.")))?.as_os_str().to_owned()));
            }
            Some("{selection}" | "%sel%") => {
                anyhow::ensure!(!selected.is_empty(), "{}", tx("Önce dosyaları seçin.", "Select files first."));
                arguments.extend(selected.iter().map(|p| Arg::Path(p.as_os_str().to_owned())));
            }
            _ => arguments.push(Arg::Text(token)),
        }
    }
    Ok(arguments)
}

fn valid_program(program: &str) -> bool {
    let expanded = expand_path(program);
    !expanded.is_empty() && (!rf_core::addrcmd::has_dir_part(&expanded) || Path::new(&expanded).is_absolute())
}

pub(crate) fn run(command: QuickCommand, folder: Option<PathBuf>, selection: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let arguments = match program_arguments(&command, folder.as_deref(), &selection) {
        Ok(args) => args,
        Err(err) => return launch_error(err, window, cx),
    };
    let window = window.window_handle();
    let (tx_result, result) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let run = || {
            let program = expand_path(&command.program);
            let path = PathBuf::from(&program);
            let exe = if path.is_absolute() && accepts_program(&path) {
                path
            } else {
                let line = rf_core::addrcmd::CommandLine { program, args: String::new() };
                rf_win::runfind::find(&[line], Path::new(""))
                    .ok_or_else(|| anyhow::anyhow!("{}", tx("Program bulunamadı.", "Program not found.")))?.exe
            };
            launch(exe, arguments, folder)
        };
        let _ = tx_result.send(run());
    });
    cx.spawn(async move |cx| match result.await {
        Ok(Ok(Some(folder))) => {
            cx.update(|cx| crate::workspace::route_ipc_shown(folder.to_string_lossy().into_owned(), cx));
        }
        Ok(Err(err)) => {
            let _ = window.update(cx, |_, window, cx| launch_error(err, window, cx));
        }
        _ => {}
    }).detach();
}

pub(crate) fn edit(index: Option<usize>, window: &mut Window, cx: &mut App) {
    let current = index.and_then(|i| cx.global::<Settings>().toolbar_commands.get(i)).cloned();
    let initial = current.clone().unwrap_or(QuickCommand {
        label: String::new(), program: String::new(), arguments: String::new(), icon: None, tooltip: String::new(), in_menu: false,
    });
    let label = cx.new(|cx| InputState::new(window, cx).default_value(initial.label).placeholder(tx("Düğme adı", "Button label")));
    let tooltip = cx.new(|cx| InputState::new(window, cx).default_value(initial.tooltip)
        .placeholder(tx("Düğme veya program adı", "Button or program name")));
    let program = cx.new(|cx| InputState::new(window, cx).default_value(initial.program).placeholder(r"C:\Tools\tool.exe"));
    let args = cx.new(|cx| InputState::new(window, cx).default_value(initial.arguments).placeholder("--input {selection}"));
    let icon = cx.new(|cx| InputState::new(window, cx).default_value(initial.icon.unwrap_or_default())
        .placeholder(tx("Program simgesini kullan", "Use the program's icon")));
    let form = CommandEditor {
        index, current, label, tooltip, program, args, icon, in_menu: initial.in_menu,
        labels: Labels {
            label: tx("Düğme adı (isteğe bağlı)", "Button label (optional)"),
            tooltip: tx("Araç ipucu (isteğe bağlı)", "Tooltip (optional)"),
            program: tx("Program yolu veya PATH üzerindeki adı", "Program path or name on PATH"),
            args: tx("Bağımsız değişkenler (isteğe bağlı)", "Arguments (optional)"),
            hint: tx(
                "{folder} açık klasörü, {selection} seçilen her yolu ayrı bir bağımsız değişken olarak ekler.",
                "{folder} passes the current folder. {selection} passes each selected path as a separate argument.",
            ),
            icon: tx("Simge (isteğe bağlı)", "Icon (optional)"),
            browse: tx("Gözat…", "Browse…"),
            menu: tx("Açılır menüde göster", "Show in menu"),
        },
    };
    crate::workspace::show_dialog(tx("Araç çubuğu komutu", "Toolbar command"), form, window, cx);
}

// Resolve the translation keys once, along with the placeholders.
struct Labels {
    label: &'static str,
    tooltip: &'static str,
    program: &'static str,
    args: &'static str,
    hint: &'static str,
    icon: &'static str,
    browse: &'static str,
    menu: &'static str,
}

struct CommandEditor {
    index: Option<usize>,
    current: Option<QuickCommand>,
    label: Entity<InputState>,
    tooltip: Entity<InputState>,
    program: Entity<InputState>,
    args: Entity<InputState>,
    icon: Entity<InputState>,
    in_menu: bool,
    labels: Labels,
}

impl Focusable for CommandEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.label.focus_handle(cx)
    }
}

impl Form for CommandEditor {
    fn field_row(&self, window: &Window, cx: &App) -> Option<usize> {
        // The name and tooltip share the first row.
        [(&self.label, 0), (&self.tooltip, 0), (&self.program, 1), (&self.args, 2), (&self.icon, 3)]
            .into_iter().find_map(|(field, row)| field.focus_handle(cx).is_focused(window).then_some(row))
    }

    fn body(&self, window: &Window, cx: &mut Context<Dialog<Self>>) -> (Div, Colors) {
        let p = crate::theme::Palette::for_window(window);
        let labels = &self.labels;
        let icon = self.icon.clone();
        let browse = crate::settings_view::button("browse-command-icon", &p, labels.browse,
            move |window, cx| pick_icon(icon.clone(), window, cx));
        let editor = cx.weak_entity();
        let switch = crate::settings_view::switch("command-in-menu", &p, self.in_menu, move |_, cx| {
            let _ = editor.update(cx, |dialog, cx| {
                dialog.form.in_menu = !dialog.form.in_menu;
                cx.notify();
            });
        });
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex().min_w_0().gap(space::XS).child(label).child(crate::text_menu::input(input))
        };
        let rows = v_flex().gap(space::SM)
            .child(h_flex().flex_none().gap(space::SM).items_end()
                .child(field(labels.label, &self.label).flex_1())
                .child(field(labels.tooltip, &self.tooltip).flex_1()))
            .child(field(labels.program, &self.program).flex_none())
            .child(field(labels.args, &self.args).flex_none()
                .child(typography::CAPTION.apply(div()).text_color(p.text_secondary).child(labels.hint)))
            .child(h_flex().flex_none().gap(space::SM).items_end()
                .child(field(labels.icon, &self.icon).flex_1()).child(browse))
            .child(h_flex().flex_none().pt(space::XS).justify_between().gap(space::MD)
                .child(labels.menu).child(switch));
        (rows, p.dialog_colors())
    }

    fn submit(&self, cx: &mut App) -> Result<(), &'static str> {
        let (program, icon) = command_paths(&self.program.read(cx).value(), &self.icon.read(cx).value())?;
        let command = QuickCommand {
            label: self.label.read(cx).value().trim().to_owned(), program,
            arguments: self.args.read(cx).value().to_string(), icon,
            tooltip: self.tooltip.read(cx).value().trim().to_owned(), in_menu: self.in_menu,
        };
        settings::update(cx, |s| save_command(&mut s.toolbar_commands, self.index, self.current.as_ref(), command));
        Ok(())
    }
}

fn save_command(commands: &mut Vec<QuickCommand>, index: Option<usize>, current: Option<&QuickCommand>, command: QuickCommand) {
    // Another window may have removed or changed this row while the form was open.
    if let Some(i) = index {
        if let Some(row) = commands.get_mut(i) && Some(&*row) == current {
            *row = command;
        }
    } else {
        commands.push(command);
    }
}

fn command_paths(program: &str, icon: &str) -> Result<(String, Option<String>), &'static str> {
    let program = program.trim().trim_matches('"');
    let icon = icon.trim().trim_matches('"');
    if !valid_program(program) {
        return Err(tx("Programın adını veya tam yolunu girin.", "Enter a program name or absolute path."));
    }
    if !icon.is_empty() && !Path::new(&expand_path(icon)).is_absolute() {
        return Err(tx("Simge dosyasının tam yolunu girin.", "Enter the full path to an icon file."));
    }
    Ok((program.to_owned(), (!icon.is_empty()).then(|| icon.to_owned())))
}

fn pick_icon(input: Entity<InputState>, window: &Window, cx: &mut App) {
    let window = window.window_handle();
    let (send, receive) = futures::channel::oneshot::channel();
    let title = tx("Simge seçin", "Choose an icon");
    let files = tx("Simge dosyaları", "Icon files");
    rf_win::sta::run(move |owner| {
        let _ = send.send(rf_win::dialogs::pick(owner, title, rf_win::dialogs::Pick::File { filters: &[(files, "*.ico;*.png;*.exe;*.lnk")] }));
    });
    cx.spawn(async move |cx| {
        if let Ok(Some(path)) = receive.await {
            let _ = window.update(cx, |_, window, cx| input.update(cx, |input, cx| {
                input.set_value(path.to_string_lossy().into_owned(), window, cx);
            }));
        }
    }).detach();
}

pub(crate) fn controls(index: usize, command: QuickCommand, p: &crate::theme::Palette) -> impl IntoElement {
    use crate::settings_view::button;
    h_flex().gap_2()
        .child(button(("edit-quick-command", index), p, tx("Düzenle", "Edit"), move |window, cx| edit(Some(index), window, cx)))
        .child(button(("remove-quick-command", index), p, tx("Kaldır", "Remove"), move |_, cx| {
            settings::update(cx, |s| {
                if s.toolbar_commands.get(index) == Some(&command) {
                    s.toolbar_commands.remove(index);
                }
            });
        }))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use super::{Arg, QuickCommand, command_paths, program_arguments, save_command, valid_program};

    #[test]
    fn the_editor_rejects_relative_paths_and_keeps_a_blank_icon_optional() {
        assert!(command_paths("   ", "").is_err());
        assert!(command_paths(r"tools\app.exe", "").is_err());
        assert!(command_paths("tool", "icon.ico").is_err());
        assert_eq!(command_paths(" \"tool\" ", "  "), Ok(("tool".into(), None)));
        let icon = if cfg!(windows) { r"C:\My Icons\tool.ico" } else { "/My Icons/tool.ico" };
        assert_eq!(command_paths("tool", &format!(" \"{icon}\" ")), Ok(("tool".into(), Some(icon.into()))));
    }

    #[test]
    fn add_and_edit_keep_the_other_windows_changes() {
        let original: QuickCommand = serde_json::from_str(r#"{"program":"tool"}"#).unwrap();
        let mut commands = Vec::new();
        save_command(&mut commands, None, None, original.clone());
        let edited = QuickCommand { in_menu: true, ..original.clone() };
        save_command(&mut commands, Some(0), Some(&original), edited.clone());
        save_command(&mut commands, Some(0), Some(&original), original.clone());
        save_command(&mut commands, Some(1), Some(&original), original.clone());
        assert_eq!(commands, [edited]);
    }

    #[test]
    fn an_icon_only_command_does_not_require_a_button_label() {
        let mut command: QuickCommand = serde_json::from_str(r#"{"program":"C:\\Tools\\update_all.bat","tooltip":"Update tools"}"#).unwrap();
        assert_eq!(command.button_label(), None);
        assert_eq!(command.name(), "update_all");
        assert_eq!(command.tooltip_text(), "Update tools");
        assert_eq!(command.menu_label(), "Update tools");
        command.tooltip.clear();
        assert_eq!(command.tooltip_text(), "update_all");
    }

    #[test]
    fn toolbar_accepts_environment_paths_and_commands_saved_before_icons() {
        let command: QuickCommand = serde_json::from_str(r#"{"label":"Editor","program":"%SystemRoot%\\notepad.exe","arguments":"\"%sel%\""}"#).unwrap();
        assert!(valid_program(&command.program));
        assert!(!valid_program(r"relative\tool.exe"));
        assert!(command.icon.is_none());
        assert_eq!(command.button_label(), Some("Editor"));
        assert_eq!(command.tooltip_text(), "Editor");
        assert!(!command.in_menu);
        assert_eq!(command.icon_path(), Some(format!(r"{}\notepad.exe", std::env::var("SystemRoot").unwrap())));
        let path = Path::new(r"C:\A folder\file.txt").to_path_buf();
        assert_eq!(program_arguments(&command, None, std::slice::from_ref(&path)).unwrap(), vec![Arg::Path(path.into_os_string())]);
    }

    #[test]
    fn placeholders_keep_spaces_and_expand_to_separate_arguments() {
        let command = QuickCommand { label: "Tool".into(), program: "tool.exe".into(), arguments: r#"--name "two words" {folder} {selection}"#.into(), icon: None, tooltip: String::new(), in_menu: false };
        let folder = Path::new(r"C:\A folder\");
        let files = [folder.join("one & two.txt"), folder.join("три.txt")];
        let arguments = program_arguments(&command, Some(folder), &files).unwrap();
        assert_eq!(arguments, [
            Arg::Text(OsString::from("--name")),
            Arg::Text(OsString::from("two words")),
            Arg::Path(folder.as_os_str().to_owned()),
            Arg::Path(files[0].clone().into_os_string()),
            Arg::Path(files[1].clone().into_os_string()),
        ]);
        assert!(program_arguments(&command, Some(folder), &[]).is_err());
        assert!(program_arguments(&command, None, &files).is_err());
    }

    #[test]
    fn putting_a_command_in_the_menu_survives_a_settings_round_trip() {
        let command: QuickCommand = toml::from_str("label = 'My tool'\nprogram = 'tool.exe'\ntooltip = 'Run the tool'\nin_menu = true").unwrap();
        let saved = toml::to_string(&command).unwrap();
        let restored: QuickCommand = toml::from_str(&saved).unwrap();
        assert_eq!(command, restored);
        assert!(restored.in_menu);
        assert_eq!(restored.menu_label(), "My tool");
    }
}
