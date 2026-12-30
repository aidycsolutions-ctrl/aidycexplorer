//! Preferencias en ~/.config/aidycexplorer/settings.ini.

use std::path::{Path, PathBuf};

use gtk::gio::{self, prelude::*};
use gtk::glib::{self, KeyFile, KeyFileFlags};

use crate::fs;

/// Grupo con el estado de la ventana.
pub const VIEW: &str = "explorer";
const PLACES: &str = "places";
const OPEN: &str = "open";

/// Sección de la barra lateral con las carpetas ancladas en ella. La primera es la
/// de las carpetas de siempre: se puede renombrar, pero no quitar.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub name: String,
    pub folders: Vec<PathBuf>,
}

fn file() -> PathBuf {
    glib::user_config_dir().join("aidycexplorer/settings.ini")
}

pub fn load() -> KeyFile {
    let keys = KeyFile::new();
    // La primera vez no hay archivo: valen los valores de siempre.
    let _ = keys.load_from_file(file(), KeyFileFlags::NONE);
    keys
}

/// Cambia el archivo partiendo de lo que tenga ahora: otra ventana pudo tocarlo.
pub fn edit(change: impl FnOnce(&KeyFile)) -> Result<(), String> {
    let file = file();
    let keys = KeyFile::new();
    if let Err(error) = keys.load_from_file(&file, KeyFileFlags::NONE) {
        // Un archivo que no se entiende no se pisa: puede tener las carpetas ancladas.
        if !error.matches(glib::FileError::Noent) {
            return Err(format!("{}: {error}", file.display()));
        }
    }
    let before = keys.to_data();
    change(&keys);
    if keys.to_data() == before {
        return Ok(());
    }
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/")))
        .map_err(|error| error.to_string())?;
    keys.save_to_file(&file).map_err(|error| error.to_string())
}

/// Las listas van separadas por espacios: ni las URI ni los tipos MIME los llevan.
fn words(keys: &KeyFile, group: &str, key: &str) -> Vec<String> {
    let text = keys.string(group, key).unwrap_or_default();
    text.split_whitespace().map(Into::into).collect()
}

// --- Barra lateral ----------------------------------------------------------

pub fn sections(keys: &KeyFile) -> Vec<Section> {
    let mut sections: Vec<Section> = (0..)
        .map_while(|index| {
            let name = keys.string(PLACES, &format!("section{index}")).ok()?;
            let folders = words(keys, PLACES, &format!("folders{index}"))
                .iter()
                .filter_map(|uri| gio::File::for_uri(uri).path())
                .collect();
            Some(Section {
                name: name.into(),
                folders,
            })
        })
        .collect();
    if sections.is_empty() {
        sections.push(Section {
            name: "Lugares".into(),
            folders: Vec::new(),
        });
    }
    sections
}

fn set_sections(keys: &KeyFile, sections: &[Section]) {
    // Falla si aún no existe, que es justo lo que se busca.
    let _ = keys.remove_group(PLACES);
    for (index, section) in sections.iter().enumerate() {
        let folders: Vec<String> = section
            .folders
            .iter()
            .map(|path| fs::uri_of(path))
            .collect();
        keys.set_string(PLACES, &format!("section{index}"), &section.name);
        keys.set_string(PLACES, &format!("folders{index}"), &folders.join(" "));
    }
}

pub fn edit_sections(change: impl FnOnce(&mut Vec<Section>)) -> Result<(), String> {
    edit(|keys| {
        let mut all = sections(keys);
        change(&mut all);
        set_sections(keys, &all);
    })
}

/// Ancla la carpeta en una sección, que se crea si hace falta; `None` la quita.
pub fn pin(sections: &mut Vec<Section>, folder: &Path, section: Option<&str>) {
    for section in sections.iter_mut() {
        section.folders.retain(|known| known != folder);
    }
    let Some(name) = section else { return };
    let index = sections
        .iter()
        .position(|section| section.name == name)
        .unwrap_or_else(|| {
            sections.push(Section {
                name: name.into(),
                folders: Vec::new(),
            });
            sections.len() - 1
        });
    sections[index].folders.push(folder.into());
}

// --- Audio y video que no abre el reproductor integrado ----------------------

pub fn opens_outside(content: &str) -> bool {
    words(&load(), OPEN, "external")
        .iter()
        .any(|known| known == content)
}

pub fn set_opens_outside(content: &str, outside: bool) -> Result<(), String> {
    edit(|keys| {
        let mut types = words(keys, OPEN, "external");
        types.retain(|known| known != content);
        if outside {
            types.push(content.into());
        }
        keys.set_string(OPEN, "external", &types.join(" "));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_survive_a_round_trip() {
        let keys = KeyFile::new();
        let mut all = sections(&keys);
        assert_eq!(all.len(), 1);
        let odd = Path::new("/tmp/a b;c #1 ñ%20");
        pin(&mut all, odd, Some("Lugares"));
        pin(&mut all, Path::new("/srv"), Some("Trabajo = [x]; \"y\""));
        all.push(Section {
            name: "Vacía".into(),
            folders: Vec::new(),
        });
        set_sections(&keys, &all);

        let text = keys.to_data();
        let read = KeyFile::new();
        read.load_from_data(&text, KeyFileFlags::NONE).unwrap();
        assert_eq!(sections(&read), all);

        // Anclar en otra sección la mueve, no la duplica.
        pin(&mut all, odd, Some("Vacía"));
        assert!(all[0].folders.is_empty());
        assert_eq!(all[2].folders, [odd]);
        pin(&mut all, odd, None);
        assert!(all[2].folders.is_empty());
    }
}
