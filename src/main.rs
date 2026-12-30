//! AidyCExplorer: explorador de archivos ligero para GTK 3.

mod archives;
mod disks;
mod fs;
mod mime;
mod player;
mod settings;
mod sizes;
mod ui;
mod wallpaper;

use std::ffi::OsString;
use std::process::ExitCode;

use gtk::glib;

const HELP: &str = "\
Explorador de archivos de AidyCOS

Uso: aidycexplorer [CARPETA|ARCHIVO]

También acepta file:// y trash://

Opciones:
  --set-default     abre las carpetas de tu usuario con AidyCExplorer
  --unset-default   deja de hacerlo
  --version         muestra la versión
  -h, --help        muestra esta ayuda";

fn main() -> ExitCode {
    let mut location: Option<OsString> = None;
    let mut options = true;
    for argument in std::env::args_os().skip(1) {
        match argument.to_str() {
            Some("--") if options => options = false,
            Some("-h" | "--help") if options => {
                println!("{HELP}");
                return ExitCode::SUCCESS;
            }
            Some("--version") if options => {
                println!("aidycexplorer {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some("--set-default") if options => {
                return report(mime::set_directory_handler(&mimeapps()))
            }
            Some("--unset-default") if options => {
                return report(mime::clear_directory_handler(&mimeapps()))
            }
            Some(text) if options && text.starts_with('-') => {
                eprintln!("Opción desconocida: {text}\n\n{HELP}");
                return ExitCode::from(2);
            }
            _ => {
                location.get_or_insert(argument);
            }
        }
    }

    // Antes de iniciar GTK: de aquí sale el app_id de Wayland y el WM_CLASS de X11.
    glib::set_prgname(Some("aidycexplorer"));
    glib::set_application_name("AidyCExplorer");
    if let Err(error) = gtk::init() {
        eprintln!("No se puede abrir AidyCExplorer: {error}");
        return ExitCode::FAILURE;
    }
    gtk::gdk::set_program_class("aidycexplorer");
    ui::run(location.as_deref());
    ExitCode::SUCCESS
}

fn mimeapps() -> std::path::PathBuf {
    glib::user_config_dir().join("mimeapps.list")
}

fn report(result: std::io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("No se pudo cambiar {}: {error}", mimeapps().display());
            ExitCode::FAILURE
        }
    }
}
