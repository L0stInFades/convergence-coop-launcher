//! What Steam knows: where the game is, and who is signed in.

use std::{
    fs, io, iter,
    path::{Path, PathBuf},
    process::Command,
};

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use super::{vdf, win};

pub const APP_ID: u32 = 1245620;
const ACTIVE: &str = r"Software\Valve\Steam\ActiveProcess";
/// SteamID64 of account 0 in the public universe.
const ID64_BASE: u64 = 76561197960265728;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Session {
    Absent,
    SignedOut,
    Online(u32),
    Offline(u32),
}

pub struct Game {
    pub exe: PathBuf,
    /// Steam's `EAppState` bits.
    pub state: u32,
}

impl Game {
    /// Steam is writing to the game folder, or found damage in it.
    ///
    /// "Update required" (2) alone is fine: it is the resting state of someone
    /// who told Steam not to update until launch, and nothing is being written.
    pub fn unsettled(&self) -> bool {
        const FILES_MISSING: u32 = 1 << 5;
        const FILES_CORRUPT: u32 = 1 << 7;
        const UPDATE_RUNNING: u32 = 1 << 8;
        const UPDATE_STARTED: u32 = 1 << 10;
        const UNINSTALLING: u32 = 1 << 11;
        const RECONFIGURING_TO_STOPPING: u32 = 0xFF << 16;
        self.state
            & (FILES_MISSING
                | FILES_CORRUPT
                | UPDATE_RUNNING
                | UPDATE_STARTED
                | UNINSTALLING
                | RECONFIGURING_TO_STOPPING)
            != 0
    }
}

pub fn folder() -> Option<PathBuf> {
    win::reg_str(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")
        .or_else(|| win::reg_str(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"))
        .map(PathBuf::from)
        .filter(|dir| dir.join("steam.exe").is_file())
}

/// Steam's own folder, then every library the user added.
pub fn libraries(steam: &Path) -> Vec<PathBuf> {
    let folders = fs::read_to_string(steam.join(r"steamapps\libraryfolders.vdf"))
        .ok()
        .and_then(|text| vdf::parse(&text));
    let added = folders
        .iter()
        .filter_map(|root| root.get("libraryfolders"))
        .flat_map(|list| list.entries())
        .filter_map(|(_, library)| library.get("path")?.text().map(PathBuf::from));
    iter::once(steam.to_path_buf()).chain(added).collect()
}

/// Looks for the app manifest in every library. The app list inside
/// `libraryfolders.vdf` lags behind fresh installs, so it is not consulted.
pub fn find_game(steam: &Path) -> Option<Game> {
    libraries(steam).into_iter().find_map(|library| {
        let apps = library.join("steamapps");
        let manifest = fs::read_to_string(apps.join(format!("appmanifest_{APP_ID}.acf"))).ok()?;
        let manifest = vdf::parse(&manifest)?;
        let app = manifest.get("AppState")?;
        let exe = apps.join("common").join(app.get("installdir")?.text()?).join(r"Game\eldenring.exe");
        let state = app.get("StateFlags")?.text()?.parse().ok()?;
        exe.is_file().then_some(Game { exe, state })
    })
}

pub fn session(steam: &Path) -> Session {
    // The pid survives in the registry when Steam crashes; the process does not.
    let running = win::reg_u32(HKEY_CURRENT_USER, ACTIVE, "pid")
        .filter(|&pid| pid != 0)
        .and_then(win::image_of)
        .and_then(|image| image.file_name().map(|name| name.eq_ignore_ascii_case("steam.exe")))
        .unwrap_or(false);
    if !running {
        return Session::Absent;
    }
    match win::reg_u32(HKEY_CURRENT_USER, ACTIVE, "ActiveUser") {
        None | Some(0) => Session::SignedOut,
        Some(user) if wants_offline(steam, user) => Session::Offline(user),
        Some(user) => Session::Online(user),
    }
}

fn wants_offline(steam: &Path, user: u32) -> bool {
    fs::read_to_string(steam.join(r"config\loginusers.vdf"))
        .ok()
        .and_then(|text| vdf::parse(&text))
        .and_then(|root| {
            let entry = root.get("users")?.get(&id64(user).to_string())?;
            entry.get("WantsOfflineMode")?.text().map(|flag| flag == "1")
        })
        .unwrap_or(false)
}

pub fn id64(user: u32) -> u64 {
    ID64_BASE + user as u64
}

pub fn start(steam: &Path) -> io::Result<()> {
    Command::new(steam.join("steam.exe")).arg("-silent").spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(state: u32) -> Game {
        Game { exe: PathBuf::new(), state }
    }

    #[test]
    fn only_a_changing_install_is_unsettled() {
        assert!(!game(4).unsettled(), "fully installed");
        assert!(!game(4 | 2).unsettled(), "update pending, not started");
        assert!(game(4 | 2 | 1024).unsettled(), "update started");
        assert!(game(4 | 1 << 20).unsettled(), "downloading");
        assert!(game(4 | 1 << 17).unsettled(), "validating");
    }

    #[test]
    fn finds_a_game_steam_has_not_listed_yet() {
        let base = std::env::temp_dir().join(format!("gate-steam-{}", std::process::id()));
        let (steam, library) = (base.join("Steam"), base.join("Library"));
        let game = library.join(r"steamapps\common\ELDEN RING\Game");
        fs::create_dir_all(steam.join("steamapps")).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("eldenring.exe"), b"").unwrap();
        fs::write(
            steam.join(r"steamapps\libraryfolders.vdf"),
            format!(
                "\"libraryfolders\" {{ \"1\" {{ \"path\" \"{}\" \"apps\" {{ }} }} }}",
                library.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        let manifest = library.join(format!(r"steamapps\appmanifest_{APP_ID}.acf"));
        fs::write(&manifest, r#""AppState" { "StateFlags" "4" "installdir" "ELDEN RING" }"#).unwrap();

        let found = find_game(&steam).unwrap();
        assert_eq!((found.exe, found.state), (game.join("eldenring.exe"), 4));

        fs::remove_file(game.join("eldenring.exe")).unwrap();
        assert!(find_game(&steam).is_none(), "a manifest without the game is not an install");
        fs::remove_dir_all(base).unwrap();
    }
}
