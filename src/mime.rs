//! Registra AidyCExplorer como el programa que abre las carpetas (mimeapps.list).

use std::io;
use std::path::Path;

const HANDLER: &str = "inode/directory=aidycexplorer.desktop";
const SECTION: &str = "[Default Applications]";

pub fn set_directory_handler(path: &Path) -> io::Result<()> {
    let original = read(path)?;
    let updated = render_handler(&original);
    if updated == original {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, updated)
}

/// Quita solo la línea de AidyCExplorer; borra el archivo si queda vacío.
pub fn clear_directory_handler(path: &Path) -> io::Result<()> {
    let original = read(path)?;
    let updated = render_cleared(&original);
    if updated == original {
        return Ok(());
    }
    if updated.is_empty() {
        return std::fs::remove_file(path);
    }
    std::fs::write(path, updated)
}

fn read(path: &Path) -> io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

fn is_section(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('[') && line.ends_with(']')
}

fn finish(lines: &[&str]) -> String {
    let text = lines.join("\n");
    let text = text.trim_end();
    if text.is_empty() {
        String::new()
    } else {
        format!("{text}\n")
    }
}

fn render_handler(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut in_section = false;
    let mut written = false;
    for line in text.lines() {
        if is_section(line) {
            in_section = line.trim() == SECTION;
            out.push(line);
            if in_section && !written {
                out.push(HANDLER);
                written = true;
            }
        } else if !(in_section && line.trim().starts_with("inode/directory=")) {
            out.push(line);
        }
    }
    if !written {
        if out.last().is_some_and(|line| !line.is_empty()) {
            out.push("");
        }
        out.extend([SECTION, HANDLER]);
    }
    finish(&out)
}

fn render_cleared(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|line| line.trim() != HANDLER).collect();
    let mut out: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if lines[index].trim() == SECTION {
            // Una sección que se quedó sin nada también sobra.
            let next = (index + 1..lines.len()).find(|&i| !lines[i].trim().is_empty());
            if next.is_none_or(|i| is_section(lines[i])) {
                index = next.unwrap_or(lines.len());
                continue;
            }
        }
        out.push(lines[index]);
        index += 1;
    }
    finish(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_and_clears_only_our_handler() {
        let other =
            "[Default Applications]\ntext/html=firefox.desktop\n\n[Added Associations]\na=b\n";
        let set = render_handler(other);
        assert_eq!(set.matches(HANDLER).count(), 1);
        assert_eq!(render_handler(&set), set);
        assert_eq!(render_cleared(&set), other);

        let replaced = render_handler("[Default Applications]\ninode/directory=nautilus.desktop\n");
        assert_eq!(replaced, format!("{SECTION}\n{HANDLER}\n"));
        assert_eq!(render_cleared(&replaced), "");
        assert_eq!(render_handler(""), format!("{SECTION}\n{HANDLER}\n"));
    }
}
