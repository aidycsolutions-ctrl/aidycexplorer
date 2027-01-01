//! Operaciones de archivos. No usa GTK, así que se prueba sin pantalla.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use gtk::gio::{self, prelude::*};
use gtk::glib;

use crate::archives::is_archive;

#[derive(Clone, Debug, PartialEq)]
pub enum Location {
    Trash,
    Folder(PathBuf),
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    /// Fecha de creación, o la de modificación si el disco no la guarda.
    pub created: Option<SystemTime>,
    /// De dónde vino, si está en la papelera.
    pub origin: Option<PathBuf>,
    /// Icono propio de la carpeta: un nombre del tema o la ruta de una imagen.
    pub icon: Option<String>,
}

fn fail<T>(message: impl Into<String>) -> io::Result<T> {
    Err(io::Error::other(message.into()))
}

// --- Textos -----------------------------------------------------------------

pub fn human_size(size: u64) -> String {
    if size < 1024 {
        return format!("{size} B");
    }
    let mut value = size as f64 / 1024.0;
    for unit in ["KB", "MB", "GB"] {
        if value < 1024.0 {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.1} TB")
}

/// «1 elemento», «12 elementos».
pub fn count(number: usize, noun: &str) -> String {
    format!("{number} {noun}{}", if number == 1 { "" } else { "s" })
}

const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
];

/// Fecha corta para la lista: «Hoy 18:11», «Ayer 09:02», «3 mar 2024».
pub fn friendly_mtime(timestamp: i64) -> String {
    glib::DateTime::now_local().map_or_else(|_| String::new(), |now| friendly_date(timestamp, &now))
}

fn friendly_date(timestamp: i64, now: &glib::DateTime) -> String {
    let Ok(when) = glib::DateTime::from_unix_local(timestamp) else {
        return String::new();
    };
    if timestamp <= 0 {
        return String::new();
    }
    let clock = format!("{:02}:{:02}", when.hour(), when.minute());
    if when.ymd() == now.ymd() {
        return format!("Hoy {clock}");
    }
    if now
        .add_days(-1)
        .is_ok_and(|yesterday| when.ymd() == yesterday.ymd())
    {
        return format!("Ayer {clock}");
    }
    let (year, month, day) = when.ymd();
    let month = MONTHS[month as usize - 1];
    if year == now.year() {
        format!("{day} {month} {clock}")
    } else {
        format!("{day} {month} {year}")
    }
}

pub fn format_clock(seconds: Option<f64>) -> String {
    let Some(seconds) = seconds else {
        return "--:--".into();
    };
    let total = seconds as u64;
    let (hours, minutes, secs) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

// --- Tipos de archivo -------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Media {
    Audio,
    Video,
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

pub fn is_image(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "ico"
    )
}

/// Los formatos que entienden todos los programas que ponen el fondo.
pub fn is_wallpaper(path: &Path) -> bool {
    matches!(extension(path).as_str(), "png" | "jpg" | "jpeg" | "webp")
}

/// Audio o vídeo que abre el reproductor integrado.
pub fn media_kind(path: &Path) -> Option<Media> {
    match extension(path).as_str() {
        "mp3" | "wav" | "ogg" | "oga" | "opus" | "flac" | "m4a" | "aac" | "wma" | "aiff"
        | "aif" | "mka" => Some(Media::Audio),
        "mp4" | "m4v" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "flv" | "3gp" | "mpg" | "mpeg"
        | "ts" | "ogv" => Some(Media::Video),
        _ => None,
    }
}

/// Tipo legible para la lista y el panel, adivinado solo por el nombre.
pub fn kind_label(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "Carpeta".into();
    }
    let ext = extension(path);
    let upper = ext.to_uppercase();
    if is_image(path) {
        return format!("Imagen {upper}");
    }
    match media_kind(path) {
        Some(Media::Audio) => return format!("Audio {upper}"),
        Some(Media::Video) => return format!("Vídeo {upper}"),
        None => {}
    }
    let known = match ext.as_str() {
        "pdf" => "Documento PDF",
        "doc" | "docx" | "odt" | "rtf" => "Documento",
        "xls" | "xlsx" | "ods" | "csv" => "Hoja de cálculo",
        "ppt" | "pptx" | "odp" => "Presentación",
        _ if is_archive(path) => "Archivo comprimido",
        "deb" => "Paquete",
        "appimage" => "Aplicación",
        "desktop" => "Lanzador",
        "sh" | "py" => "Script",
        "md" | "txt" => "Texto",
        "json" | "xml" => "Datos",
        "html" | "htm" => "Página web",
        "iso" => "Imagen de disco",
        _ if guess_type(path).starts_with("text/") => "Texto",
        _ if (1..=5).contains(&ext.chars().count()) => return format!("Archivo {upper}"),
        _ => "Archivo",
    };
    known.into()
}

pub fn icon_name(entry: &DirEntry) -> &'static str {
    if entry.is_dir {
        return "folder";
    }
    if is_image(&entry.path) {
        return "image-x-generic";
    }
    match media_kind(&entry.path) {
        Some(Media::Audio) => return "audio-x-generic",
        Some(Media::Video) => return "video-x-generic",
        None => {}
    }
    match extension(&entry.path).as_str() {
        "pdf" => "application-pdf",
        "deb" => "package-x-generic",
        _ if is_archive(&entry.path) => "package-x-generic",
        "py" | "sh" => "text-x-script",
        "desktop" => "application-x-desktop",
        _ => "text-x-generic",
    }
}

fn guess_type(path: &Path) -> String {
    gio::content_type_guess(path.file_name(), None).0.into()
}

/// Tipo MIME para «Abrir con…».
pub fn content_type(path: &Path) -> String {
    if path.is_dir() {
        "inode/directory".into()
    } else {
        guess_type(path)
    }
}

// --- Listados ---------------------------------------------------------------

fn entry_for(path: PathBuf, origin: Option<PathBuf>) -> DirEntry {
    let name = origin
        .as_deref()
        .unwrap_or(&path)
        .file_name()
        .unwrap_or_default();
    let info = fs::metadata(&path).ok();
    let is_dir = info.as_ref().is_some_and(|info| info.is_dir());
    DirEntry {
        name: name.to_string_lossy().into_owned(),
        is_dir,
        icon: if is_dir { folder_icon(&path) } else { None },
        size: info.as_ref().map_or(0, |info| info.len()),
        mtime: info.as_ref().map_or(0, |info| info.mtime()),
        created: info.and_then(|info| info.created().or_else(|_| info.modified()).ok()),
        path,
        origin,
    }
}

/// Sin mayúsculas ni acentos, pero con la ñ aparte de la n.
fn fold(text: &str) -> String {
    let split = glib::normalize(glib::casefold(text), glib::NormalizeMode::Default);
    let kept: String = split
        .chars()
        .filter(|char| *char == '\u{303}' || !('\u{300}'..='\u{36f}').contains(char))
        .collect();
    glib::normalize(kept, glib::NormalizeMode::DefaultCompose).into()
}

pub fn starts_with(name: &str, prefix: &str) -> bool {
    fold(name).starts_with(&fold(prefix))
}

fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

pub fn list_directory(path: &Path, show_hidden: bool) -> io::Result<Vec<DirEntry>> {
    let mut entries = Vec::new();
    for child in fs::read_dir(path)? {
        let child = child?;
        if show_hidden || !is_hidden(&child.file_name()) {
            entries.push(entry_for(child.path(), None));
        }
    }
    Ok(entries)
}

/// «12 elementos» para el panel de detalles; deja de contar en 5000.
pub fn folder_count(path: &Path) -> String {
    const LIMIT: usize = 5000;
    let Ok(children) = fs::read_dir(path) else {
        return "Sin acceso".into();
    };
    match children
        .flatten()
        .filter(|child| !is_hidden(&child.file_name()))
        .take(LIMIT)
        .count()
    {
        0 => "Vacía".into(),
        LIMIT => format!("Más de {LIMIT} elementos"),
        number => count(number, "elemento"),
    }
}

/// Lo que se puede reproducir junto a `path`, por nombre, y la posición de `path`.
pub fn media_playlist(path: &Path, show_hidden: bool) -> (Vec<PathBuf>, usize) {
    let mut siblings = path
        .parent()
        .and_then(|parent| list_directory(parent, show_hidden).ok())
        .unwrap_or_default();
    siblings.retain(|entry| !entry.is_dir && media_kind(&entry.path).is_some());
    siblings.sort_by_cached_key(|entry| entry.name.to_lowercase());
    match siblings.iter().position(|entry| entry.path == path) {
        Some(index) => (
            siblings.into_iter().map(|entry| entry.path).collect(),
            index,
        ),
        None => (vec![path.to_path_buf()], 0),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FolderSize {
    pub size: u64,
    pub files: u64,
    /// Falso si se canceló o alguna subcarpeta no se pudo leer.
    pub complete: bool,
}

/// Bytes bajo `root`, sin seguir enlaces ni entrar en otros discos. Los enlaces
/// duros cuentan una vez, como en `du`.
pub fn folder_size(root: &Path, cancelled: &AtomicBool) -> FolderSize {
    let mut total = FolderSize {
        size: 0,
        files: 0,
        complete: true,
    };
    let Ok(device) = fs::metadata(root).map(|info| info.dev()) else {
        return FolderSize {
            complete: false,
            ..total
        };
    };
    let mut seen = HashSet::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(children) = fs::read_dir(folder) else {
            total.complete = false;
            continue;
        };
        for child in children {
            if cancelled.load(Ordering::Relaxed) {
                return FolderSize {
                    complete: false,
                    ..total
                };
            }
            let Ok((child, info)) =
                child.and_then(|child| child.metadata().map(|info| (child, info)))
            else {
                total.complete = false;
                continue;
            };
            if info.is_dir() {
                if info.dev() == device {
                    pending.push(child.path());
                }
            } else if info.nlink() == 1 || seen.insert((info.dev(), info.ino())) {
                total.files += 1;
                total.size += info.len();
            }
        }
    }
    total
}

/// «1.2 GB · 3 450 archivos» para el panel de detalles.
pub fn describe_folder_size(result: &FolderSize) -> String {
    let digits = result.files.to_string();
    let mut files = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            files.push(' ');
        }
        files.push(digit);
    }
    let plural = if result.files == 1 { "" } else { "s" };
    let partial = if result.complete {
        ""
    } else {
        " (sin acceso a todo)"
    };
    format!(
        "{} · {files} archivo{plural}{partial}",
        human_size(result.size)
    )
}

// --- Icono propio de una carpeta --------------------------------------------

// Se guarda en «.directory» dentro de la carpeta, como hace Dolphin: así viaja con
// ella y los dos programas muestran lo mismo.
const FOLDER_FILE: &str = ".directory";
const FOLDER_GROUP: &str = "Desktop Entry";

pub fn folder_icon(folder: &Path) -> Option<String> {
    let file = folder.join(FOLDER_FILE);
    if !file.is_file() {
        return None;
    }
    let keys = glib::KeyFile::new();
    keys.load_from_file(file, glib::KeyFileFlags::NONE).ok()?;
    keys.string(FOLDER_GROUP, "Icon").ok().map(Into::into)
}

/// Cambia el icono, o lo quita con `None`; el resto del archivo se conserva.
pub fn set_folder_icon(folder: &Path, icon: Option<&str>) -> io::Result<()> {
    let file = folder.join(FOLDER_FILE);
    let keys = glib::KeyFile::new();
    if present(&file) {
        let flags = glib::KeyFileFlags::KEEP_COMMENTS | glib::KeyFileFlags::KEEP_TRANSLATIONS;
        keys.load_from_file(&file, flags)
            .map_err(io::Error::other)?;
    }
    if let Some(icon) = icon {
        keys.set_string(FOLDER_GROUP, "Icon", icon);
    } else {
        // Falla si no tenía icono, que es justo lo que se busca.
        let _ = keys.remove_key(FOLDER_GROUP, "Icon");
        if keys.keys(FOLDER_GROUP).is_ok_and(|keys| keys.is_empty()) {
            let _ = keys.remove_group(FOLDER_GROUP);
        }
    }
    let text = keys.to_data();
    if !text.trim().is_empty() {
        fs::write(file, text.as_str())
    } else if present(&file) {
        fs::remove_file(file)
    } else {
        Ok(())
    }
}

// --- Copiar, mover, renombrar, borrar ---------------------------------------

/// Existe aunque sea un enlace roto: así nunca se pisa nada.
fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|info| info.is_dir())
}

fn resolved(path: &Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// La ruta sin enlaces ni «..» en sus carpetas, pero sin seguir el propio elemento.
fn location_of(path: &Path) -> Option<PathBuf> {
    Some(resolved(path.parent()?).join(path.file_name()?))
}

fn name_of(path: &Path) -> io::Result<&OsStr> {
    path.file_name()
        .ok_or_else(|| io::Error::other("El nombre no es válido"))
}

fn validate_name(name: &str) -> io::Result<&str> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return fail("El nombre no es válido");
    }
    Ok(name)
}

/// Una ruta libre en `directory`: «nombre (copia).txt». El punto de «v1.2» en una carpeta
/// no es una extensión.
pub fn unique_destination(directory: &Path, name: &OsStr, is_dir: bool) -> PathBuf {
    let as_path = Path::new(name);
    let (stem, suffix) = match as_path.extension() {
        Some(ext) if !is_dir && !ext.is_empty() && !is_hidden(name) => {
            let mut suffix = OsString::from(".");
            suffix.push(ext);
            (as_path.file_stem().unwrap_or(name), suffix)
        }
        _ => (name, OsString::new()),
    };
    let mut candidate = directory.join(name);
    let mut number = 1;
    while present(&candidate) {
        let mut labeled = stem.to_os_string();
        labeled.push(if number == 1 {
            " (copia)".into()
        } else {
            format!(" (copia {number})")
        });
        labeled.push(&suffix);
        candidate = directory.join(labeled);
        number += 1;
    }
    candidate
}

fn destination(src: &Path, dest_dir: &Path, verb: &str) -> io::Result<PathBuf> {
    src.symlink_metadata()?;
    if is_real_dir(src) && resolved(dest_dir).starts_with(resolved(src)) {
        return fail(format!("No se puede {verb} una carpeta dentro de sí misma"));
    }
    fs::create_dir_all(dest_dir)?;
    Ok(unique_destination(
        dest_dir,
        name_of(src)?,
        is_real_dir(src),
    ))
}

pub fn copy_entry(src: &Path, dest_dir: &Path) -> io::Result<()> {
    copy_tree(src, &destination(src, dest_dir, "copiar")?)
}

pub fn move_entry(src: &Path, dest_dir: &Path) -> io::Result<()> {
    move_path(src, &destination(src, dest_dir, "mover")?)
}

/// Copia todo lo que pueda y, si algo falló, lo cuenta al final.
fn copy_tree(src: &Path, dest: &Path) -> io::Result<()> {
    let mut errors = Vec::new();
    copy_into(src, dest, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        fail(errors.join("\n"))
    }
}

fn copy_into(src: &Path, dest: &Path, errors: &mut Vec<String>) {
    let (from, to) = (gio::File::for_path(src), gio::File::for_path(dest));
    let flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
    if !is_real_dir(src) {
        if let Err(error) = from.copy(&to, flags, gio::Cancellable::NONE, None) {
            errors.push(format!("{}: {error}", src.display()));
        }
        return;
    }
    let children = fs::create_dir(dest).and_then(|()| fs::read_dir(src));
    match children {
        Err(error) => errors.push(format!("{}: {error}", src.display())),
        Ok(children) => {
            for child in children {
                match child {
                    Ok(child) => copy_into(&child.path(), &dest.join(child.file_name()), errors),
                    Err(error) => errors.push(format!("{}: {error}", src.display())),
                }
            }
        }
    }
    // Fechas y permisos: que no se puedan conservar no invalida la copia.
    let _ = from.copy_attributes(&to, flags, gio::Cancellable::NONE);
}

fn move_path(src: &Path, dest: &Path) -> io::Result<()> {
    match fs::rename(src, dest) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            copy_tree(src, dest)?;
            remove(src)
        }
        result => result,
    }
}

fn remove(path: &Path) -> io::Result<()> {
    if is_real_dir(path) {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

pub fn rename_entry(src: &Path, new_name: &str) -> io::Result<PathBuf> {
    let dest = src.with_file_name(validate_name(new_name)?);
    if dest != src && present(&dest) {
        return fail("Ya existe un elemento con ese nombre");
    }
    fs::rename(src, &dest)?;
    Ok(dest)
}

pub fn make_directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let folder = parent.join(validate_name(name)?);
    fs::create_dir(&folder)?;
    Ok(folder)
}

fn assert_protected(path: &Path) -> io::Result<()> {
    let home = glib::home_dir();
    match location_of(path) {
        Some(real) if real != resolved(&home) && Some(&real) != location_of(&home).as_ref() => {
            Ok(())
        }
        _ => fail("Esa carpeta no se puede borrar"),
    }
}

pub fn delete_path(path: &Path) -> io::Result<()> {
    assert_protected(path)?;
    remove(path)
}

/// Lo arrastrado que tiene sentido llevar a `dest_dir`: soltar algo donde ya está,
/// sobre sí mismo o en una subcarpeta suya no hace nada.
pub fn drop_sources(sources: Vec<PathBuf>, dest_dir: &Path) -> Vec<PathBuf> {
    let mut sources = sources;
    sources.retain(|src| {
        src.parent() != Some(dest_dir)
            && src != dest_dir
            && !(is_real_dir(src) && resolved(dest_dir).starts_with(resolved(src)))
    });
    sources
}

// --- Papelera ---------------------------------------------------------------

#[cfg(not(test))]
fn data_dir() -> PathBuf {
    glib::user_data_dir()
}
#[cfg(test)]
use tests::data_dir;

pub fn trash_files() -> PathBuf {
    data_dir().join("Trash/files")
}

fn trash_info(trash_name: &OsStr) -> PathBuf {
    let mut name = trash_name.to_os_string();
    name.push(".trashinfo");
    data_dir().join("Trash/info").join(name)
}

pub fn move_to_trash(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    assert_protected(&path)?;
    path.symlink_metadata()?;
    let files = trash_files();
    let name = name_of(&path)?;
    let mut trash_name = name.to_os_string();
    fs::create_dir_all(&files)?;
    fs::create_dir_all(files.with_file_name("info"))?;
    if location_of(&path).is_some_and(|real| real.starts_with(resolved(&files.with_file_name(""))))
    {
        return fail("Ese elemento ya está en la papelera");
    }
    let mut number = 1;
    while present(&files.join(&trash_name)) || present(&trash_info(&trash_name)) {
        number += 1;
        trash_name = name.to_os_string();
        trash_name.push(format!("_{number}"));
    }
    let uri = gio::File::for_path(&path).uri();
    let stamp = glib::DateTime::now_local()
        .and_then(|now| now.format("%Y-%m-%dT%H:%M:%S"))
        .map_err(io::Error::other)?;
    let info = trash_info(&trash_name);
    fs::write(
        &info,
        format!(
            "[Trash Info]\nPath={}\nDeletionDate={stamp}\n",
            uri.trim_start_matches("file://")
        ),
    )?;
    move_path(&path, &files.join(&trash_name)).inspect_err(|_| {
        let _ = fs::remove_file(&info);
    })
}

fn read_origin(info: &Path) -> Option<PathBuf> {
    let text = String::from_utf8_lossy(&fs::read(info).ok()?).into_owned();
    let raw = text
        .lines()
        .find_map(|line| line.strip_prefix("Path="))?
        .trim();
    // Otros programas pueden dejar la ruta sin codificar.
    gio::File::for_uri(&format!("file://{raw}"))
        .path()
        .or_else(|| raw.starts_with('/').then(|| raw.into()))
}

pub fn list_trash() -> io::Result<Vec<DirEntry>> {
    let files = trash_files();
    fs::create_dir_all(&files)?;
    let mut entries = Vec::new();
    for child in fs::read_dir(files)? {
        let child = child?;
        entries.push(entry_for(
            child.path(),
            read_origin(&trash_info(&child.file_name())),
        ));
    }
    Ok(entries)
}

fn forget_trash_info(path: &Path) -> io::Result<()> {
    match fs::remove_file(trash_info(name_of(path)?)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `path` es el elemento dentro de la papelera.
pub fn restore_trash(path: &Path) -> io::Result<PathBuf> {
    let name = name_of(path)?;
    path.symlink_metadata()?;
    let target = read_origin(&trash_info(name)).unwrap_or_else(|| glib::home_dir().join(name));
    let parent = target.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(parent)?;
    let dest = unique_destination(parent, name_of(&target)?, is_real_dir(path));
    move_path(path, &dest)?;
    forget_trash_info(path)?;
    Ok(dest)
}

pub fn delete_trash_item(path: &Path) -> io::Result<()> {
    if present(path) {
        remove(path)?;
    }
    forget_trash_info(path)
}

// --- Rutas y URIs -----------------------------------------------------------

pub fn uri_of(path: &Path) -> String {
    gio::File::for_path(path).uri().into()
}

/// Lo que otra app dejó en el portapapeles, en cualquiera de los dos formatos: las rutas
/// y si las cortó. El de GNOME lleva «copy» o «cut» en la primera línea.
pub fn parse_copied(text: &str) -> (Vec<PathBuf>, bool) {
    let lines: Vec<&str> = text.lines().collect();
    let cut = lines.first().is_some_and(|line| line.trim() == "cut");
    (paths_from_uris(&lines), cut)
}

/// Rutas locales de un text/uri-list; el resto de esquemas se ignora.
pub fn paths_from_uris<S: AsRef<str>>(uris: &[S]) -> Vec<PathBuf> {
    uris.iter()
        .filter_map(|uri| {
            let uri = uri.as_ref().trim();
            if uri.starts_with('/') {
                return Some(uri.into());
            }
            let (path, host) = glib::filename_from_uri(uri).ok()?;
            host.is_none_or(|host| host == "localhost").then_some(path)
        })
        .collect()
}

pub fn user_places() -> Vec<(&'static str, PathBuf)> {
    use glib::UserDirectory as Dir;
    let home = glib::home_dir();
    let mut places = vec![("Inicio", home.clone())];
    for (label, directory, fallback) in [
        ("Escritorio", Dir::Desktop, "Desktop"),
        ("Documentos", Dir::Documents, "Documents"),
        ("Descargas", Dir::Downloads, "Downloads"),
        ("Imágenes", Dir::Pictures, "Pictures"),
        ("Música", Dir::Music, "Music"),
        ("Vídeos", Dir::Videos, "Videos"),
    ] {
        let folder = glib::user_special_dir(directory).unwrap_or_else(|| home.join(fallback));
        if folder.is_dir() && !places.iter().any(|(_, known)| *known == folder) {
            places.push((label, folder));
        }
    }
    places
}

/// Lo escrito en la barra de ruta o recibido por la línea de comandos.
pub fn parse_location(text: &str, cwd: &Path) -> io::Result<Location> {
    let raw = text.trim();
    if raw.is_empty() {
        return fail("Escribe una ruta");
    }
    if ["trash://", "trash:", "trash:///", "papelera"].contains(&raw.to_lowercase().as_str()) {
        return Ok(Location::Trash);
    }
    let path = if raw.starts_with("file:") {
        match gio::File::for_uri(raw).path() {
            Some(path) => path,
            None => return fail("La dirección no tiene ruta"),
        }
    } else if raw == "~" {
        glib::home_dir()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        glib::home_dir().join(rest)
    } else {
        cwd.join(raw)
    };
    // Sin «.» ni barras repetidas, para que coincida con la barra de lugares.
    Ok(Location::Folder(path.components().collect()))
}

/// Dónde abrir la ventana y qué archivo dejar seleccionado.
pub fn resolve_start(argument: Option<&OsStr>) -> (Location, Option<PathBuf>) {
    let home = glib::home_dir();
    let location = match argument {
        None => Ok(Location::Folder(home.clone())),
        Some(text) => match text.to_str() {
            Some(text) => parse_location(text, &home),
            None => Ok(Location::Folder(home.join(text))),
        },
    };
    match location {
        Ok(Location::Trash) => (Location::Trash, None),
        Ok(Location::Folder(path)) if path.is_dir() => (Location::Folder(path), None),
        Ok(Location::Folder(path)) if path.is_file() => (
            Location::Folder(path.parent().unwrap_or(&home).to_path_buf()),
            Some(path),
        ),
        _ => (Location::Folder(home), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("aidycexplorer-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Las pruebas nunca usan la papelera de verdad.
    pub fn data_dir() -> PathBuf {
        static DIR: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| scratch("trash"));
        DIR.join("data")
    }

    #[test]
    fn texts() {
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 << 40), "5.0 TB");
        assert_eq!(format_clock(Some(3725.9)), "1:02:05");
        assert_eq!(format_clock(None), "--:--");
        let size = FolderSize {
            size: 0,
            files: 1_234_567,
            complete: false,
        };
        assert_eq!(
            describe_folder_size(&size),
            "0 B · 1 234 567 archivos (sin acceso a todo)"
        );
        assert_eq!(kind_label(Path::new("a/FOTO.JPG"), false), "Imagen JPG");
        assert_eq!(
            kind_label(Path::new("a/x.rar"), false),
            "Archivo comprimido"
        );

        let at = |y, m, d, h| glib::DateTime::from_local(y, m, d, h, 5, 0.0).unwrap();
        let now = at(2026, 1, 1, 10);
        let show = |when: glib::DateTime| friendly_date(when.to_unix(), &now);
        assert_eq!(show(at(2026, 1, 1, 9)), "Hoy 09:05");
        assert_eq!(show(at(2025, 12, 31, 23)), "Ayer 23:05");
        assert_eq!(show(at(2025, 12, 30, 23)), "30 dic 2025");
        assert_eq!(friendly_date(0, &now), "");
    }

    #[test]
    fn copies_never_overwrite() {
        let dir = scratch("copy");
        let (src, dest) = (dir.join("src"), dir.join("dest"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/a.tar.gz"), "hola").unwrap();
        std::os::unix::fs::symlink("no-existe", src.join("roto")).unwrap();

        copy_entry(&src, &dest).unwrap();
        copy_entry(&src, &dest).unwrap();
        copy_entry(&src, &dest).unwrap();
        for name in ["src", "src (copia)", "src (copia 2)"] {
            assert_eq!(
                fs::read_to_string(dest.join(name).join("sub/a.tar.gz")).unwrap(),
                "hola"
            );
            assert_eq!(
                fs::read_link(dest.join(name).join("roto")).unwrap(),
                Path::new("no-existe")
            );
        }
        assert!(copy_entry(&src, &src.join("sub")).is_err());
        assert!(move_entry(&src, &src.join("nueva")).is_err());

        // Un enlace roto en el destino también cuenta como ocupado.
        move_entry(&src.join("roto"), &dest).unwrap();
        fs::write(dir.join("roto"), "x").unwrap();
        move_entry(&dir.join("roto"), &dest).unwrap();
        assert!(dest.join("roto").is_symlink());
        assert_eq!(fs::read_to_string(dest.join("roto (copia)")).unwrap(), "x");

        assert_eq!(
            unique_destination(&dest, OsStr::new("n.txt"), false),
            dest.join("n.txt")
        );
        assert!(rename_entry(&dest.join("src"), "src (copia)").is_err());
        assert!(rename_entry(&dest.join("src"), "../fuera").is_err());
        assert!(drop_sources(vec![dest.join("src")], &dest).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn created_is_not_the_modification_date() {
        let dir = scratch("created");
        let file = fs::File::create(dir.join("a")).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        // Hay discos que no guardan la fecha de creación.
        let expected = file.metadata().unwrap().created();
        let entry = &list_directory(&dir, false).unwrap()[0];
        assert_eq!(entry.mtime, 0);
        assert_eq!(
            entry.created,
            Some(expected.unwrap_or(SystemTime::UNIX_EPOCH))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folder_icon_keeps_the_rest_of_the_file() {
        let dir = scratch("icon");
        let file = dir.join(".directory");
        set_folder_icon(&dir, None).unwrap();
        assert!(!file.exists());

        set_folder_icon(&dir, Some("/fotos/mi icono.png")).unwrap();
        assert_eq!(folder_icon(&dir).as_deref(), Some("/fotos/mi icono.png"));
        set_folder_icon(&dir, None).unwrap();
        assert!(!file.exists());

        fs::write(
            &file,
            "[Desktop Entry]\nIcon=a\nType=Directory\n\n[Dolphin]\nViewMode=1\n",
        )
        .unwrap();
        set_folder_icon(&dir, Some("folder-red")).unwrap();
        assert_eq!(folder_icon(&dir).as_deref(), Some("folder-red"));
        set_folder_icon(&dir, None).unwrap();
        assert_eq!(folder_icon(&dir), None);
        let rest = fs::read_to_string(&file).unwrap();
        assert!(
            rest.contains("Type=Directory") && rest.contains("ViewMode=1"),
            "{rest}"
        );

        fs::write(&file, "esto no es un .directory").unwrap();
        assert!(set_folder_icon(&dir, Some("folder-red")).is_err());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "esto no es un .directory"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn home_and_root_are_protected() {
        let home = glib::home_dir();
        let dotted = home.join("..").join(home.file_name().unwrap());
        for path in [Path::new("/"), &home, &dotted, &home.join("x/..")] {
            assert!(assert_protected(path).is_err(), "{path:?}");
        }
        assert!(assert_protected(&home.join("algo")).is_ok());
    }

    #[test]
    fn trash_round_trip() {
        let data = data_dir();
        let dir = data.parent().unwrap();
        assert!(trash_files().starts_with(dir), "no tocar la papelera real");
        let file = dir.join("año #1 50%.txt");
        for text in ["uno", "dos"] {
            fs::write(&file, text).unwrap();
            move_to_trash(&file).unwrap();
        }
        assert!(!file.exists());
        let listed = list_trash().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed
            .iter()
            .all(|entry| entry.origin.as_ref() == Some(&file)));
        assert!(move_to_trash(&listed[0].path).is_err());

        assert_eq!(restore_trash(&listed[0].path).unwrap(), file);
        assert_eq!(
            restore_trash(&listed[1].path).unwrap(),
            dir.join("año #1 50% (copia).txt")
        );
        assert!(list_trash().unwrap().is_empty());

        move_to_trash(&file).unwrap();
        delete_trash_item(&list_trash().unwrap()[0].path).unwrap();
        assert_eq!(
            fs::read_dir(dir.join("data/Trash/info")).unwrap().count(),
            0
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn starts_with_ignores_case_and_accents_but_not_enye() {
        assert!(starts_with("Álbum", "a"));
        assert!(starts_with("factura.pdf", "FAC"));
        assert!(starts_with("Ñandú", "ñ"));
        assert!(!starts_with("Ñandú", "n"));
        assert!(!starts_with("mi factura.pdf", "f"));
    }

    #[test]
    fn folder_size_counts_hard_links_once() {
        let dir = scratch("size");
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/a"), [0; 100]).unwrap();
        fs::hard_link(dir.join("sub/a"), dir.join("b")).unwrap();
        std::os::unix::fs::symlink("/", dir.join("raiz")).unwrap();
        let result = folder_size(&dir, &AtomicBool::new(false));
        assert_eq!((result.size, result.files, result.complete), (101, 2, true));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn locations() {
        let cwd = Path::new("/tmp");
        assert_eq!(parse_location(" Papelera ", cwd).unwrap(), Location::Trash);
        assert_eq!(
            parse_location("file:///a%20b", cwd).unwrap(),
            Location::Folder("/a b".into())
        );
        assert_eq!(
            parse_location("x/./y/", cwd).unwrap(),
            Location::Folder("/tmp/x/y".into())
        );
        assert_eq!(
            parse_location("~", cwd).unwrap(),
            Location::Folder(glib::home_dir())
        );
        assert!(parse_location("  ", cwd).is_err());
        let uris = [
            "file:///a%20b",
            "file://localhost/c",
            "http://x/y",
            "file://otro/z",
            "/d",
        ];
        assert_eq!(
            paths_from_uris(&uris),
            [Path::new("/a b"), Path::new("/c"), Path::new("/d")]
        );
        let found = |text| parse_copied(text);
        let (a, b) = (PathBuf::from("/a b"), PathBuf::from("/b"));
        assert_eq!(
            found("# nota\r\nfile:///a%20b\r\nfile:///b\r\n"),
            (vec![a.clone(), b.clone()], false)
        );
        assert_eq!(
            found("cut\nfile:///a%20b\nfile:///b"),
            (vec![a.clone(), b], true)
        );
        assert_eq!(found("copy\nfile:///a%20b"), (vec![a], false));
        assert_eq!(found(""), (vec![], false));
    }
}
