//! The two text files the chain depends on: me3 profiles (read, and extended in
//! a copy) and Seamless Co-op's settings (read and edited in place).

use std::{
    fs, io,
    io::Write,
    path::{Component, Path, PathBuf},
};

/// A DLL that me3 injects.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Native {
    pub path: PathBuf,
    /// The game carries on if this one does not load. If any other fails, me3
    /// gives up on all that follow, and on the mod's files too.
    pub optional: bool,
    disabled: bool,
}

/// The parts of a `.me3` profile the launcher needs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub savefile: Option<String>,
    /// In loading order, their paths resolved against the profile's folder.
    pub natives: Vec<Native>,
}

impl Profile {
    pub fn load(path: &Path) -> io::Result<Self> {
        let base = path.parent().unwrap_or(Path::new("."));
        Ok(Self::parse(&fs::read_to_string(path)?, base))
    }

    fn parse(source: &str, base: &Path) -> Self {
        let mut profile = Self::default();
        let mut table = "";
        for line in source.lines().map(str::trim) {
            if line.starts_with('[') {
                table = line.trim_matches(['[', ']']);
                if NATIVES.contains(&table) {
                    profile.natives.push(Native::default());
                }
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            if table.is_empty() && key == "savefile" {
                profile.savefile = string(value);
            }
            if let Some(native) = profile.natives.last_mut().filter(|_| NATIVES.contains(&table)) {
                match key {
                    "path" => native.path = resolve(base, &string(value).unwrap_or_default()),
                    "optional" => native.optional = value.starts_with("true"),
                    "enabled" => native.disabled = value.starts_with("false"),
                    _ => {}
                }
            }
        }
        profile.natives.retain(|native| !native.disabled);
        profile
    }
}

/// me3 accepts either name for the list of DLLs, but not both in one file.
const NATIVES: [&str; 2] = ["natives", "native"];

/// The text of a profile that works from any folder and lists one more DLL,
/// loaded last and optional.
pub fn extended(source: &str, base: &Path, dll: &Path) -> String {
    let spell = |path: &Path| format!("\"{}\"", path.to_string_lossy().replace('\\', r"\\"));
    let mut text = String::with_capacity(2 * source.len());
    for line in source.lines() {
        let path = line
            .split_once('=')
            .filter(|(key, _)| ["path", "source"].contains(&key.trim()))
            .and_then(|(key, value)| Some((key, string(value.trim())?)));
        match path {
            // Joined but not folded: this is the path me3 itself would arrive
            // at, and the spelling `locate` looks for in its logs.
            Some((key, path)) => text += &format!("{key}= {}", spell(&base.join(path))),
            None => text += line,
        }
        text.push('\n');
    }
    let short = source.lines().any(|line| line.trim() == "[[native]]");
    let natives = NATIVES[short as usize];
    text + &format!("\n[[{natives}]]\npath = {}\noptional = true\n", spell(dll))
}

/// A quoted TOML string. The only escape that paths need is the backslash.
fn string(value: &str) -> Option<String> {
    let quote = value.chars().next().filter(|c| "'\"".contains(*c))?;
    let (text, _) = value[1..].split_once(quote)?;
    Some(if quote == '"' { text.replace(r"\\", r"\") } else { text.to_owned() })
}

/// Joins and folds `.` and `..`, because the profiles spell paths as `./../mod`.
fn resolve(base: &Path, path: &str) -> PathBuf {
    let mut full = PathBuf::new();
    for part in base.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    full
}

/// `ersc_settings.ini`, edited without disturbing its comments or layout.
pub struct Settings {
    path: PathBuf,
    text: String,
}

impl Settings {
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let text = fs::read_to_string(&path)?;
        Ok(Self { path, text })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.find(key).map(|(start, end)| self.text[start..end].trim())
    }

    pub fn flag(&self, key: &str) -> Option<bool> {
        self.get(key).map(|value| value != "0")
    }

    /// Returns false when the file has no such key.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        let Some((start, end)) = self.find(key) else {
            return false;
        };
        self.text.replace_range(start..end, &format!(" {value}"));
        true
    }

    /// Replaces the file in one step, so a crash cannot leave half of it.
    pub fn save(&self) -> io::Result<()> {
        let draft = self.path.with_extension("ini.tmp");
        let mut file = fs::File::create(&draft)?;
        file.write_all(self.text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&draft, &self.path)
    }

    /// Byte range of everything after `key =` up to the line break.
    fn find(&self, key: &str) -> Option<(usize, usize)> {
        let mut offset = 0;
        for line in self.text.split_inclusive('\n') {
            let body = line.trim_end_matches(['\r', '\n']);
            if !body.trim_start().starts_with([';', '#', '['])
                && let Some((name, _)) = body.split_once('=')
                && name.trim().eq_ignore_ascii_case(key)
            {
                return Some((offset + name.len() + 1, offset + body.len()));
            }
            offset += line.len();
        }
        None
    }
}

/// Characters that survive the ini file and can be typed on any keyboard.
pub fn password_char(c: char) -> bool {
    c.is_ascii_graphic() && !";#\"=".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = "profileVersion = \"v1\"\r\nsavefile = \"ER0000.cnv\"\r\n\r\n[[supports]]\r\ngame = \"eldenring\"\r\n\
        [[package]]\r\nid = \"convergence-er\"\r\npath = \"./../mod\"\r\n\
        [[natives]]\r\npath = './../SeamlessCoop/ersc.dll'\r\n[[natives]]\r\npath = \"./../mod/dll/ErdTools.dll\"";
    const NATIVES: [&str; 2] =
        [r"D:\ConvergenceER\SeamlessCoop\ersc.dll", r"D:\ConvergenceER\mod\dll\ErdTools.dll"];

    fn natives(profile: &Profile) -> Vec<(&str, bool)> {
        profile.natives.iter().map(|native| (native.path.to_str().unwrap(), native.optional)).collect()
    }

    #[test]
    fn profile_lists_savefile_and_resolved_natives() {
        let profile = Profile::parse(PROFILE, Path::new(r"D:\ConvergenceER\me3"));
        assert_eq!(profile.savefile.as_deref(), Some("ER0000.cnv"));
        assert_eq!(natives(&profile), NATIVES.map(|path| (path, false)));

        let off = format!("{PROFILE}\nenabled = false\n[[package]]\nenabled = false\n");
        let profile = Profile::parse(&off, Path::new(r"D:\ConvergenceER\me3"));
        assert_eq!(natives(&profile), [(NATIVES[0], false)], "me3 does not load it either");
    }

    #[test]
    fn an_extended_profile_means_the_same_from_anywhere() {
        let dll = r"D:\ConvergenceER\ERSS-6.2.1\ERSS.dll";
        let text = extended(PROFILE, Path::new(r"D:\ConvergenceER\me3"), Path::new(dll));
        let profile = Profile::parse(&text, Path::new(r"C:\elsewhere"));
        assert_eq!(profile.savefile.as_deref(), Some("ER0000.cnv"));
        assert_eq!(natives(&profile), [(NATIVES[0], false), (NATIVES[1], false), (dll, true)]);
        assert!(text.contains(r#"path = "D:\\ConvergenceER\\me3\\./../mod""#), "{text}");
        // Both names of the list in one file would be an error to me3.
        let text = extended(&PROFILE.replace("natives", "native"), Path::new("D:\\"), Path::new(dll));
        assert!(!text.contains("natives") && text.matches("[[native]]").count() == 3, "{text}");
    }

    #[test]
    fn settings_edit_touches_one_value_only() {
        let path = std::env::temp_dir().join(format!("gate-ini-{}.ini", std::process::id()));
        let before = "[PASSWORD]\r\n\r\n; cooppassword = old comment\r\ncooppassword =\r\n\r\n[SAVE]\r\nsave_file_extension = cnvco2\r\n\r\n[LANGUAGE]\r\nmod_language_override = ";
        fs::write(&path, before).unwrap();
        let mut settings = Settings::load(path.clone()).unwrap();
        assert_eq!(settings.get("cooppassword"), Some(""));
        assert!(settings.set("cooppassword", "friends7"));
        assert!(!settings.set("no_such_key", "1"));
        settings.save().unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before.replace("cooppassword =\r\n", "cooppassword = friends7\r\n")
        );

        let mut settings = Settings::load(path.clone()).unwrap();
        assert!(settings.set("cooppassword", "x"));
        assert_eq!(settings.get("cooppassword"), Some("x"));
        assert_eq!(settings.get("save_file_extension"), Some("cnvco2"));
        fs::remove_file(path).unwrap();
    }
}
