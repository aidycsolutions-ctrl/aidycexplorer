//! Pone una imagen como fondo de pantalla, con lo que use cada escritorio.
//!
//! En AidyCOS se le pide a Jugoo, la barra: es quien lo recuerda al iniciar sesión.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use gtk::gio::{self, prelude::*};
use gtk::glib;
use serde_json::{json, Value};

use crate::fs;

/// Hasta cuándo se queda el fondo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lasts {
    Always,
    /// Nadie lo guarda: lo pone un programa suelto que muere con la sesión.
    Session,
}

type Outcome = Result<Lasts, String>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Desktop {
    Gnome,
    Cinnamon,
    Mate,
    Kde,
    Xfce,
    Lxqt,
    Lxde,
    /// Hyprland, Sway, i3… no traen fondo propio.
    Other,
}

/// `names` es `$XDG_CURRENT_DESKTOP`, como `ubuntu:GNOME`.
fn desktop(names: &str) -> Desktop {
    names
        .split(':')
        .find_map(|name| match name.to_lowercase().as_str() {
            "gnome" | "unity" | "budgie" | "pantheon" => Some(Desktop::Gnome),
            "x-cinnamon" | "cinnamon" => Some(Desktop::Cinnamon),
            "mate" => Some(Desktop::Mate),
            "kde" => Some(Desktop::Kde),
            "xfce" => Some(Desktop::Xfce),
            "lxqt" => Some(Desktop::Lxqt),
            "lxde" => Some(Desktop::Lxde),
            _ => None,
        })
        .unwrap_or(Desktop::Other)
}

/// Tarda: llama a otros programas. Hay que usarla fuera del hilo de la ventana.
pub fn set(image: &Path) -> Outcome {
    if !image.is_file() {
        return Err("La imagen ya no está ahí".into());
    }
    let path = image
        .to_str()
        .ok_or("El nombre de esa imagen no es válido")?;
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        if let Ok(jugoo) = UnixStream::connect(jugoo_socket()) {
            return ask_jugoo(jugoo, path);
        }
    }
    let names = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    match desktop(&names) {
        Desktop::Gnome => {
            let uri = fs::uri_of(image);
            // El modo oscuro lleva su propia imagen desde GNOME 42.
            let keys = [("picture-uri", &*uri), ("picture-uri-dark", &uri)];
            write_settings("org.gnome.desktop.background", &keys)
        }
        Desktop::Cinnamon => write_settings(
            "org.cinnamon.desktop.background",
            &[("picture-uri", &fs::uri_of(image))],
        ),
        Desktop::Mate => write_settings("org.mate.background", &[("picture-filename", path)]),
        Desktop::Kde => run("plasma-apply-wallpaperimage", &[path]).map(|_| Lasts::Always),
        Desktop::Xfce => set_xfce(path),
        Desktop::Lxqt => run("pcmanfm-qt", &["--set-wallpaper", path]).map(|_| Lasts::Always),
        Desktop::Lxde => run("pcmanfm", &["--set-wallpaper", path]).map(|_| Lasts::Always),
        Desktop::Other => set_bare(path),
    }
}

// --- Jugoo ------------------------------------------------------------------

fn jugoo_socket() -> PathBuf {
    glib::user_runtime_dir().join("jugoo/qt-center.sock")
}

fn ask_jugoo(stream: UnixStream, path: &str) -> Outcome {
    let failed = |error: std::io::Error| format!("Jugoo no respondió: {error}");
    // Jugoo se da 5 segundos para cada cosa.
    let patience = Some(Duration::from_secs(8));
    stream.set_read_timeout(patience).map_err(failed)?;
    stream.set_write_timeout(patience).map_err(failed)?;
    let mut lines = BufReader::new(&stream).lines();
    let mut request = |op: &str, payload: Value| -> Result<(), String> {
        let message = json!({"v": 1, "op": op, "id": op, "payload": payload});
        (&stream)
            .write_all(format!("{message}\n").as_bytes())
            .map_err(failed)?;
        for line in &mut lines {
            let reply: Value =
                serde_json::from_str(&line.map_err(failed)?).map_err(|error| error.to_string())?;
            let refused = reply["op"] == "error";
            // Por el mismo sitio llegan avisos de la barra que no son para nosotros;
            // el error de una orden que no conoce viene sin `id`.
            if reply["id"] != op && !(refused && reply["id"].is_null()) {
                continue;
            }
            let payload = &reply["payload"];
            if !refused && payload["ok"] == true {
                return Ok(());
            }
            let reason = payload["error"].as_str().or(payload["message"].as_str());
            return Err(reason.unwrap_or("Jugoo no pudo cambiar el fondo").into());
        }
        Err("Jugoo se cerró sin responder".into())
    };
    request("desktop_wallpaper.apply", json!({ "path": path }))?;
    // Solo se guarda si se pudo poner; así Jugoo lo repone al iniciar sesión.
    request(
        "settings.set",
        json!({"key": "pantalla.desktop_wallpaper_path", "value": path}),
    )?;
    Ok(Lasts::Always)
}

// --- Escritorios completos --------------------------------------------------

fn write_settings(schema: &str, values: &[(&str, &str)]) -> Outcome {
    // `Settings::new` cierra el programa si el esquema no está instalado.
    let known = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup(schema, true))
        .ok_or_else(|| format!("Falta {schema} en este equipo"))?;
    let settings = gio::Settings::new(schema);
    for (key, value) in values {
        if known.has_key(key) {
            settings
                .set_string(key, value)
                .map_err(|error| error.to_string())?;
        }
    }
    // Con «sin imagen» el cambio no se vería.
    if known.has_key("picture-options") && settings.string("picture-options") == "none" {
        settings
            .set_string("picture-options", "zoom")
            .map_err(|error| error.to_string())?;
    }
    gio::Settings::sync();
    Ok(Lasts::Always)
}

/// Xfce guarda un fondo por monitor y área de trabajo.
fn set_xfce(path: &str) -> Outcome {
    const CHANNEL: [&str; 2] = ["-c", "xfce4-desktop"];
    let list = run("xfconf-query", &[&CHANNEL[..], &["-l"]].concat())?;
    let mut found = false;
    for property in list.lines().filter(|line| line.ends_with("/last-image")) {
        let change = ["-p", property, "-s", path];
        run("xfconf-query", &[&CHANNEL[..], &change].concat())?;
        found = true;
    }
    if !found {
        return Err("Xfce aún no tiene ningún fondo que cambiar: elige uno en sus ajustes".into());
    }
    Ok(Lasts::Always)
}

// --- Hyprland, Sway, i3… ----------------------------------------------------

fn set_bare(path: &str) -> Outcome {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        if !installed("feh") {
            return Err("Instala feh para poder cambiar el fondo".into());
        }
        return run("feh", &["--bg-fill", path]).map(|_| Lasts::Session);
    }
    // swww pasó a llamarse awww; `query` solo responde si está en marcha.
    for program in ["awww", "swww"] {
        if installed(program) && run(program, &["query"]).is_ok() {
            return run(program, &["img", path]).map(|_| Lasts::Always);
        }
    }
    if !running("hyprpaper").is_empty() && installed("hyprctl") {
        return set_hyprpaper(path);
    }
    if installed("swaybg") {
        return start_swaybg(path);
    }
    Err("Instala swaybg para poder cambiar el fondo".into())
}

fn set_hyprpaper(path: &str) -> Outcome {
    let monitors = run("hyprctl", &["-j", "monitors"])?;
    let monitors: Value = serde_json::from_str(&monitors).map_err(|error| error.to_string())?;
    // Las versiones nuevas ya no lo necesitan y lo rechazan.
    let _ = run("hyprctl", &["hyprpaper", "preload", path]);
    for monitor in monitors.as_array().into_iter().flatten() {
        let target = format!("{},{path}", monitor["name"].as_str().unwrap_or_default());
        let reply = run("hyprctl", &["hyprpaper", "wallpaper", &target])?;
        // Algunas versiones fallan sin decirlo en el código de salida.
        if reply.to_lowercase().starts_with("error") {
            return Err(reply);
        }
    }
    Ok(Lasts::Session)
}

fn start_swaybg(path: &str) -> Outcome {
    let before = running("swaybg");
    let mut child = Command::new("swaybg")
        .args(["-m", "fill", "-i", path])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0) // sigue al cerrar el explorador
        .spawn()
        .map_err(|error| error.to_string())?;
    // El anterior se quita cuando el nuevo ya se ve, para que no parpadee.
    std::thread::sleep(Duration::from_millis(600));
    if let Ok(Some(_)) = child.try_wait() {
        return Err("swaybg no pudo mostrar la imagen".into());
    }
    if !before.is_empty() {
        let before: Vec<&str> = before.iter().map(String::as_str).collect();
        let _ = run("kill", &before);
    }
    // Recoge el proceso cuando lo sustituya el siguiente fondo.
    std::thread::spawn(move || child.wait());
    Ok(Lasts::Session)
}

// --- Programas --------------------------------------------------------------

fn installed(program: &str) -> bool {
    glib::find_program_in_path(program).is_some()
}

/// Los procesos del usuario con ese nombre.
fn running(program: &str) -> Vec<String> {
    let user = std::os::unix::fs::MetadataExt::uid(&match std::fs::metadata("/proc/self") {
        Ok(process) => process,
        Err(_) => return Vec::new(),
    });
    run("pgrep", &["-x", "-u", &user.to_string(), program])
        .map(|pids| pids.lines().map(Into::into).collect())
        .unwrap_or_default()
}

/// Devuelve lo que escribe; `timeout` evita esperar para siempre a uno colgado.
fn run(program: &str, arguments: &[&str]) -> Result<String, String> {
    if !installed(program) {
        return Err(format!("Falta el programa {program}"));
    }
    let output = Command::new("timeout")
        .args(["10", program])
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if output.status.success() {
        return Ok(text(&output.stdout));
    }
    let reason = text(&output.stderr);
    Err(if reason.is_empty() {
        format!("{program} no pudo cambiar el fondo")
    } else {
        format!("{program}: {reason}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_desktops() {
        assert_eq!(desktop("ubuntu:GNOME"), Desktop::Gnome);
        assert_eq!(desktop("X-Cinnamon"), Desktop::Cinnamon);
        assert_eq!(desktop("KDE"), Desktop::Kde);
        assert_eq!(desktop("Hyprland"), Desktop::Other);
        assert_eq!(desktop(""), Desktop::Other);
    }

    /// Responde como Jugoo y devuelve lo que le pidieron.
    fn jugoo(replies: &'static [&'static str]) -> (Outcome, Vec<Value>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            let mut lines = BufReader::new(&theirs).lines();
            for reply in replies {
                let Some(Ok(line)) = lines.next() else { break };
                asked.push(serde_json::from_str(&line).unwrap());
                (&theirs).write_all(reply.as_bytes()).unwrap();
            }
            asked
        });
        let outcome = ask_jugoo(ours, "/tmp/ñ \"a\".png");
        (outcome, server.join().unwrap())
    }

    #[test]
    fn jugoo_applies_and_then_remembers() {
        let (outcome, asked) = jugoo(&[
            "{\"v\":1,\"op\":\"bar.live\",\"payload\":{}}\n\
             {\"v\":1,\"op\":\"result\",\"id\":\"desktop_wallpaper.apply\",\"payload\":{\"ok\":true}}\n",
            "{\"v\":1,\"op\":\"settings.changed\",\"payload\":{}}\n\
             {\"v\":1,\"op\":\"result\",\"id\":\"settings.set\",\"payload\":{\"ok\":true,\"changed\":false}}\n",
        ]);
        assert_eq!(outcome, Ok(Lasts::Always));
        assert_eq!(asked[0]["payload"]["path"], "/tmp/ñ \"a\".png");
        assert_eq!(
            asked[1]["payload"]["key"],
            "pantalla.desktop_wallpaper_path"
        );
        assert_eq!(asked[1]["payload"]["value"], "/tmp/ñ \"a\".png");
    }

    #[test]
    fn jugoo_refusals_are_reported_and_not_saved() {
        let (outcome, asked) = jugoo(&[
            "{\"op\":\"result\",\"id\":\"desktop_wallpaper.apply\",\"payload\":{\"ok\":false,\"error\":\"no va\"}}\n",
        ]);
        assert_eq!(outcome, Err("no va".into()));
        assert_eq!(asked.len(), 1);
        let (outcome, _) =
            jugoo(&["{\"op\":\"error\",\"payload\":{\"message\":\"unknown op\"}}\n"]);
        assert_eq!(outcome, Err("unknown op".into()));
        assert!(jugoo(&[]).0.is_err());
    }
}
