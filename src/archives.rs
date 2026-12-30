//! Extrae archivos comprimidos. No usa GTK, así que se prueba sin pantalla.
//!
//! El trabajo lo hace bsdtar. Los que tienen contraseña van a 7z, que la lee de su
//! entrada: bsdtar la necesitaría en sus argumentos, a la vista de otros usuarios.
//!
//! Todo se extrae en una carpeta oculta dentro del destino y solo se coloca en su
//! sitio si terminó bien: un fallo o una cancelación no dejan nada a medias, y nunca
//! se reemplaza lo que ya había.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gtk::glib;

use crate::fs::unique_destination;

/// Las largas primero: «.tar.gz» debe ganar a «.gz».
const SUFFIXES: [&str; 16] = [
    ".tar.bz2", ".tar.zst", ".tar.gz", ".tar.xz", ".tbz2", ".tzst", ".tar", ".tgz", ".tbz", ".txz",
    ".zip", ".rar", ".bz2", ".7z", ".gz", ".xz",
];
const DAMAGED: &str = "El archivo está dañado o no es un comprimido válido";

#[derive(Debug)]
pub enum Error {
    Cancelled,
    /// `wrong`: ya se dio una y no era.
    PasswordNeeded {
        wrong: bool,
    },
    /// El texto está listo para enseñarlo.
    Failed(String),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Failed(format!("No se pudo extraer: {error}"))
    }
}

fn fail<T>(message: impl Into<String>) -> Result<T, Error> {
    Err(Error::Failed(message.into()))
}

/// El nombre sin su extensión de comprimido y la extensión: («fotos», «.tar.gz»).
fn split(path: &Path) -> Option<(String, &'static str)> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    let suffix = SUFFIXES
        .into_iter()
        .find(|suffix| lower.ends_with(suffix) && lower.len() > suffix.len())?;
    Some((name[..name.len() - suffix.len()].into(), suffix))
}

pub fn is_archive(path: &Path) -> bool {
    split(path).is_some()
}

/// Extrae en `dest` y devuelve el archivo o la carpeta que creó.
pub fn extract(
    archive: &Path,
    dest: &Path,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<PathBuf, Error> {
    extract_with(
        glib::find_program_in_path,
        archive,
        dest,
        password,
        cancelled,
    )
}

fn extract_with(
    find: impl Fn(&'static str) -> Option<PathBuf>,
    archive: &Path,
    dest: &Path,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<PathBuf, Error> {
    let Some((stem, suffix)) = split(archive) else {
        return fail("No es un archivo comprimido conocido");
    };
    if !archive.is_file() {
        return fail("El archivo ya no existe");
    }
    let staging = match new_staging(dest) {
        Ok(staging) => staging,
        Err(error) => {
            return fail(format!(
                "No se puede escribir en {}: {error}\nPrueba con «Extraer en…».",
                dest.display()
            ))
        }
    };
    let result = (|| {
        // La de fuera es privada; la de dentro nace con los permisos normales.
        let inside = staging.join("x");
        fs::create_dir(&inside)?;
        match suffix {
            ".gz" | ".bz2" | ".xz" => {
                extract_single(&find, archive, &inside.join(&stem), suffix, cancelled)?;
            }
            _ => extract_many(&find, archive, &inside, suffix, password, cancelled)?,
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        put_in_place(&inside, dest, &stem)
    })();
    remove_tree(&staging);
    result
}

fn new_staging(dest: &Path) -> io::Result<PathBuf> {
    let mut number = 0;
    loop {
        let path = dest.join(format!(
            ".aidycexplorer-extraer-{}-{number}",
            std::process::id()
        ));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
            result => return result.map(|()| path),
        }
    }
}

fn extract_single(
    find: &impl Fn(&'static str) -> Option<PathBuf>,
    archive: &Path,
    target: &Path,
    suffix: &str,
    cancelled: &AtomicBool,
) -> Result<(), Error> {
    let name = match suffix {
        ".gz" => "gzip",
        ".bz2" => "bzip2",
        _ => "xz",
    };
    let Some(program) = find(name) else {
        return fail(format!("Para extraer este archivo falta el paquete {name}"));
    };
    let mut command = Command::new(program);
    command
        .arg("-dc")
        .stdin(fs::File::open(archive)?)
        .stdout(fs::File::create(target)?);
    match run(&mut command, None, cancelled)? {
        (true, _) => Ok(()),
        (false, output) => fail(explain(&output)),
    }
}

fn extract_many(
    find: &impl Fn(&'static str) -> Option<PathBuf>,
    archive: &Path,
    target: &Path,
    suffix: &str,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<(), Error> {
    let bsdtar = find("bsdtar");
    let has = |output: &str, words: &[&str]| {
        let output = output.to_lowercase();
        words.iter().any(|word| output.contains(word))
    };
    if password.is_some() || (bsdtar.is_none() && matches!(suffix, ".zip" | ".7z")) {
        let Some(seven) = ["7z", "7zz", "7za"].into_iter().find_map(find) else {
            return fail(format!(
                "Para extraer {} falta el paquete 7zip",
                if password.is_some() {
                    "archivos con contraseña"
                } else {
                    "este archivo"
                }
            ));
        };
        let mut out = OsString::from("-o");
        out.push(target);
        // En una sesión propia no hay terminal, así que 7z lee la contraseña de su entrada.
        let mut command = Command::new("setsid");
        command
            .arg(seven)
            .args(["x", "-y", "-bd", "-bso0"])
            .arg(out)
            .arg("--")
            .arg(archive)
            .stdout(Stdio::null());
        let (ok, output) = run(&mut command, Some(password.unwrap_or_default()), cancelled)?;
        if !ok && has(&output, &["wrong password"]) {
            return Err(Error::PasswordNeeded {
                wrong: password.is_some(),
            });
        }
        return if ok { Ok(()) } else { fail(explain(&output)) };
    }
    let Some(bsdtar) = bsdtar else {
        return fail(
            "Para extraer este archivo falta bsdtar (paquete libarchive-tools o libarchive)",
        );
    };
    let mut command = Command::new(bsdtar);
    // Sin --passphrase, bsdtar pregunta por ella sin fin en un zip cifrado.
    command
        .args(["-x", "--no-same-owner", "--passphrase", "-", "-f"])
        .arg(archive)
        .arg("-C")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if suffix == ".zip" && has_dos_names(archive) {
        command.args(["--options", "zip:hdrcharset=CP850"]);
    }
    match run(&mut command, None, cancelled)? {
        (true, _) => Ok(()),
        (false, output) if has(&output, &["passphrase", "encrypt"]) => {
            if matches!(suffix, ".zip" | ".7z") {
                Err(Error::PasswordNeeded { wrong: false })
            } else {
                fail("Los RAR con contraseña todavía no se pueden extraer")
            }
        }
        (false, output) => fail(explain(&output)),
    }
}

/// Espera al programa, o lo mata si se cancela. Devuelve si acabó bien y sus errores.
fn run(
    command: &mut Command,
    input: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<(bool, String), Error> {
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    // UTF-8 para los nombres con acentos; C deja los mensajes en inglés.
    let mut child = command
        .env("LC_ALL", "C.UTF-8")
        .stderr(Stdio::piped())
        .spawn()?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // Si el programa ya terminó, su código de salida lo explica mejor.
        let _ = writeln!(stdin, "{input}");
    }
    let mut stderr = child.stderr.take().expect("se pidió con piped()");
    let log = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.by_ref().take(65536).read_to_end(&mut text);
        // Lo que sobre se lee igual: con la tubería llena el programa se pararía.
        let _ = io::copy(&mut stderr, &mut io::sink());
        String::from_utf8_lossy(&text).into_owned()
    });
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status.success(), log.join().unwrap_or_default()));
        }
        if cancelled.load(Ordering::Relaxed) {
            child.kill()?;
            child.wait()?;
            return Err(Error::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Zip hecho por programas viejos de Windows, con las ñ y los acentos en CP850.
fn has_dos_names(archive: &Path) -> bool {
    zip_names(archive).is_some_and(|names| {
        names
            .iter()
            .any(|(utf8, name)| !utf8 && std::str::from_utf8(name).is_err())
    })
}

/// Los nombres del índice del zip y si dice que son UTF-8.
/// shortcut: sin zip64; los programas que escriben en CP850 son anteriores a él.
fn zip_names(archive: &Path) -> Option<Vec<(bool, Vec<u8>)>> {
    let short = |data: &[u8], at: usize| {
        Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize)
    };
    let long = |data: &[u8], at: usize| {
        Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    let file = fs::File::open(archive).ok()?;
    let length = file.metadata().ok()?.len();
    let mut tail = vec![0; length.min(65536 + 22) as usize];
    let from = length - tail.len() as u64;
    file.read_exact_at(&mut tail, from).ok()?;
    let end = tail.windows(4).rposition(|four| four == b"PK\x05\x06")?;
    let (size, start) = (long(&tail, end + 12)?, long(&tail, end + 16)?);
    if (size + start) as u64 > length {
        return None;
    }
    let mut index = vec![0; size];
    file.read_exact_at(&mut index, start as u64).ok()?;
    let mut names = Vec::new();
    let mut at = 0;
    while index.get(at..at + 4) == Some(b"PK\x01\x02") {
        let name = short(&index, at + 28)?;
        names.push((
            short(&index, at + 8)? & 0x800 != 0,
            index.get(at + 46..at + 46 + name)?.to_vec(),
        ));
        at += 46 + name + short(&index, at + 30)? + short(&index, at + 32)?;
    }
    Some(names)
}

fn explain(output: &str) -> String {
    let lower = output.to_lowercase();
    if lower.contains("no space left") || lower.contains("disk full") {
        return "No hay espacio suficiente en el disco".into();
    }
    if output.contains("Path contains '..'") || output.contains("through symlink") {
        return "El archivo intenta escribir fuera de su carpeta. No se extrajo nada por seguridad."
            .into();
    }
    let detail = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.contains("delayed from previous"));
    match detail {
        Some(line) => format!(
            "{DAMAGED}\n\nDetalle: {}",
            line.chars().take(300).collect::<String>()
        ),
        None => DAMAGED.into(),
    }
}

/// Un único elemento queda tal cual; varios van en una carpeta con el nombre del archivo.
fn put_in_place(inside: &Path, dest: &Path, stem: &str) -> Result<PathBuf, Error> {
    let mut children = fs::read_dir(inside)?;
    let Some(first) = children.next().transpose()? else {
        return fail("El archivo comprimido está vacío");
    };
    let (source, name) = match children.next() {
        None => (first.path(), first.file_name()),
        Some(_) => (inside.to_path_buf(), stem.into()),
    };
    let is_dir = source.symlink_metadata()?.is_dir();
    if is_dir {
        make_writable(&source); // una carpeta de solo lectura no se puede mover
    }
    let target = unique_destination(dest, OsStr::new(&name), is_dir);
    fs::rename(source, &target)?;
    Ok(target)
}

fn make_writable(folder: &Path) {
    // FAT y similares no tienen permisos: ahí fallar da igual.
    if let Ok(info) = folder.symlink_metadata() {
        let mode = info.permissions().mode() | 0o700;
        let _ = fs::set_permissions(folder, fs::Permissions::from_mode(mode));
    }
}

fn remove_tree(folder: &Path) {
    fn unlock(folder: &Path) {
        make_writable(folder);
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            // `file_type` no sigue enlaces: no se sale de la carpeta.
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                unlock(&entry.path());
            }
        }
    }
    unlock(folder);
    let _ = fs::remove_dir_all(folder);
}

#[cfg(test)]
mod tests {
    use super::*;

    static GO: AtomicBool = AtomicBool::new(false);

    /// Una carpeta de trabajo con `destino` dentro, o `None` si falta algún programa.
    fn setup(name: &str, programs: &[&'static str]) -> Option<(PathBuf, PathBuf)> {
        if let Some(missing) = programs
            .iter()
            .find(|program| glib::find_program_in_path(program).is_none())
        {
            eprintln!("Prueba «{name}» saltada: falta {missing}");
            return None;
        }
        let root = std::env::temp_dir().join(format!(
            "aidycexplorer-extraer-{}-{name}",
            std::process::id()
        ));
        remove_tree(&root);
        let dest = root.join("destino");
        fs::create_dir_all(&dest).unwrap();
        Some((root, dest))
    }

    /// Ejecuta en `root` una línea de shell que prepara el comprimido.
    fn make(root: &Path, script: &str) {
        let status = Command::new("sh")
            .args(["-ec", script])
            .current_dir(root)
            .env("LC_ALL", "C.UTF-8")
            .stdout(Stdio::null())
            .status();
        assert!(status.unwrap().success(), "{script}");
    }

    fn listing(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn message(result: Result<PathBuf, Error>) -> String {
        match result {
            Err(Error::Failed(text)) => text,
            other => panic!("se esperaba un error con texto: {other:?}"),
        }
    }

    #[test]
    fn names() {
        for name in [
            "a.zip",
            "a.TAR.GZ",
            "a.tgz",
            "a.7z",
            "a.rar",
            "a.tar.zst",
            "nota.txt.gz",
        ] {
            assert!(is_archive(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "a.docx", "a.deb", ".zip", "zip"] {
            assert!(!is_archive(Path::new(name)), "{name}");
        }
        assert_eq!(split(Path::new("fotos.tar.gz")).unwrap().0, "fotos");
        assert_eq!(split(Path::new("ñ v1.2.zip")).unwrap().0, "ñ v1.2");
    }

    #[test]
    fn loose_files_get_a_folder_and_nothing_is_replaced() {
        let Some((root, dest)) = setup("loose", &["bsdtar"]) else {
            return;
        };
        make(
            &root,
            "mkdir año; echo -n a > a.txt; echo -n ñ > año/ñ.txt
             bsdtar --format zip -cf 'cosas v1.2.zip' a.txt año
             bsdtar --format zip -cf uno.zip año",
        );
        let archive = root.join("cosas v1.2.zip");
        for expected in ["cosas v1.2", "cosas v1.2 (copia)", "cosas v1.2 (copia 2)"] {
            assert_eq!(
                extract(&archive, &dest, None, &GO).unwrap(),
                dest.join(expected)
            );
        }
        let text = fs::read_to_string(dest.join("cosas v1.2/año/ñ.txt")).unwrap();
        assert_eq!(text, "ñ");
        // Una sola carpeta queda como está.
        let one = extract(&root.join("uno.zip"), &dest, None, &GO).unwrap();
        assert_eq!(one, dest.join("año"));
        assert_eq!(listing(&dest).len(), 4);
        remove_tree(&root);
    }

    #[test]
    fn single_files() {
        let Some((root, dest)) = setup("single", &["gzip", "bzip2", "xz"]) else {
            return;
        };
        make(
            &root,
            "echo -n hola > n.txt; gzip -k n.txt; bzip2 -k n.txt; xz -k n.txt; echo basura > malo.gz",
        );
        for (name, expected) in [
            ("n.txt.gz", "n.txt"),
            ("n.txt.bz2", "n (copia).txt"),
            ("n.txt.xz", "n (copia 2).txt"),
        ] {
            let result = extract(&root.join(name), &dest, None, &GO).unwrap();
            assert_eq!(result, dest.join(expected));
            assert_eq!(fs::read_to_string(result).unwrap(), "hola");
        }
        assert!(message(extract(&root.join("malo.gz"), &dest, None, &GO)).contains("dañado"));
        assert_eq!(listing(&dest).len(), 3);
        remove_tree(&root);
    }

    #[test]
    fn hostile_or_damaged_archives_leave_nothing() {
        let Some((root, dest)) = setup("hostile", &["bsdtar"]) else {
            return;
        };
        make(
            &root,
            "mkdir a b b/l; echo x > ok.txt; echo x > b/l/fuera.txt; ln -s \"$PWD\" a/l
             bsdtar --format zip -s '|^ok|../../../fuera|' -cPf sube.zip ok.txt
             bsdtar -cf enlace.tar -C a l; bsdtar -rf enlace.tar -C b l/fuera.txt
             head -c 5000 /dev/urandom > g; bsdtar --format zip -cf bien.zip g ok.txt
             head -c 900 bien.zip > roto.zip
             mkdir -p ro/sub; echo -n a > ro/sub/a; chmod 555 ro/sub ro; bsdtar -cJf ro.tar.xz ro",
        );
        for name in ["sube.zip", "enlace.tar"] {
            let text = message(extract(&root.join(name), &dest, None, &GO));
            assert!(text.contains("seguridad"), "{name}: {text}");
        }
        message(extract(&root.join("roto.zip"), &dest, None, &GO));
        assert!(listing(&dest).is_empty());
        assert!(!root.join("fuera.txt").exists());
        // Las carpetas de solo lectura sí se pueden extraer.
        let result = extract(&root.join("ro.tar.xz"), &dest, None, &GO).unwrap();
        assert_eq!(fs::read_to_string(result.join("sub/a")).unwrap(), "a");
        assert_eq!(listing(&dest), ["ro"]);
        remove_tree(&root);
    }

    #[test]
    fn old_windows_names() {
        let Some((root, dest)) = setup("dos", &["bsdtar"]) else {
            return;
        };
        make(
            &root,
            "mkdir d; echo x > d/aXo.txt; bsdtar --format zip -cf w.zip d",
        );
        let path = root.join("w.zip");
        let mut data = fs::read(&path).unwrap();
        while let Some(at) = data.windows(3).position(|three| three == b"aXo") {
            data[at + 1] = 0xa4; // ñ en CP850
        }
        // El indicador de UTF-8 también se quita, en las dos cabeceras de cada archivo.
        for (mark, flags) in [(b"PK\x03\x04", 6), (b"PK\x01\x02", 8)] {
            for at in 0..data.len() - 4 {
                if &data[at..at + 4] == mark {
                    data[at + flags + 1] &= !0x08;
                }
            }
        }
        fs::write(&path, data).unwrap();
        assert!(has_dos_names(&path));
        let result = extract(&path, &dest, None, &GO).unwrap();
        assert_eq!(listing(&result), ["año.txt"]);
        remove_tree(&root);
    }

    #[test]
    fn passwords() {
        let Some((root, dest)) = setup("passwords", &["bsdtar", "7z"]) else {
            return;
        };
        fs::write(root.join("secreto.txt"), "datos").unwrap();
        // 7z no crea zip con contraseñas fuera de ASCII; en 7z sí valen.
        for (name, secret, extra) in [
            ("a.zip", "clave 1", ""),
            ("b.zip", "clave 1", "-mem=AES256"),
            ("c.7z", "clave ñ", ""),
            ("d.7z", "clave ñ", "-mhe=on"),
        ] {
            make(
                &root,
                &format!("7z a '-p{secret}' {extra} {name} secreto.txt"),
            );
            let try_with = |password| extract(&root.join(name), &dest, password, &GO);
            assert!(
                matches!(try_with(None), Err(Error::PasswordNeeded { wrong: false })),
                "{name}"
            );
            assert!(
                matches!(
                    try_with(Some("otra")),
                    Err(Error::PasswordNeeded { wrong: true })
                ),
                "{name}"
            );
            assert!(listing(&dest).is_empty());
            let result = try_with(Some(secret)).unwrap();
            assert_eq!(fs::read_to_string(&result).unwrap(), "datos");
            fs::remove_file(result).unwrap();
        }
        remove_tree(&root);
    }

    #[test]
    fn cancelling_and_missing_programs() {
        let (root, dest) = setup("cancel", &[]).unwrap();
        make(
            &root,
            "printf '#!/bin/sh\\nexec sleep 30\\n' > lento; chmod +x lento; echo x > a.zip; echo x > a.rar",
        );
        let archive = root.join("a.zip");
        let slow = |name: &str| (name == "bsdtar").then(|| root.join("lento"));
        let start = std::time::Instant::now();
        let result = extract_with(slow, &archive, &dest, None, &AtomicBool::new(true));
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(start.elapsed() < Duration::from_secs(5));

        let nothing = |_: &str| None;
        assert!(message(extract_with(nothing, &archive, &dest, None, &GO)).contains("7zip"));
        let rar = root.join("a.rar");
        assert!(message(extract_with(nothing, &rar, &dest, None, &GO)).contains("bsdtar"));
        assert!(listing(&dest).is_empty());
        remove_tree(&root);
    }
}
