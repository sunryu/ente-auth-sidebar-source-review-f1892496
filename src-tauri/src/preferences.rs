use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{display::Choice, hotkeys::Shortcut};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Behavior {
    pub pinned: bool,
    pub auto_hide: bool,
    pub animated: bool,
    pub leave_delay: u32,
    pub animation_duration: u32,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            pinned: false,
            auto_hide: true,
            animated: true,
            leave_delay: 500,
            animation_duration: 200,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SidebarSettings {
    pub display: Choice,
    pub edge_width: u32,
    pub enter_delay: u32,
    pub behavior: Behavior,
    pub shortcuts: [Option<Shortcut>; 2],
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            display: Choice::Primary,
            edge_width: 6,
            enter_delay: 200,
            behavior: Behavior::default(),
            shortcuts: [
                Some(Shortcut::control_alt(b'A')),
                Some(Shortcut::control_alt(b'P')),
            ],
        }
    }
}

impl SidebarSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(2..=32).contains(&self.edge_width)
            || self.enter_delay > 5000
            || self.behavior.leave_delay > 5000
            || !(50..=1000).contains(&self.behavior.animation_duration)
        {
            return Err("range");
        }
        if !self.display.valid() {
            return Err("display");
        }
        if !self.shortcuts.into_iter().flatten().all(Shortcut::valid) {
            return Err("shortcut");
        }
        if self.shortcuts[0].is_some() && self.shortcuts[0] == self.shortcuts[1] {
            return Err("duplicate");
        }
        Ok(())
    }
}

pub struct Store {
    path: PathBuf,
    pub value: SidebarSettings,
    pub revision: u32,
}

impl Store {
    pub fn load(path: PathBuf) -> Self {
        let value = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<SidebarSettings>(&bytes)
                .ok()
                .filter(|settings| settings.validate().is_ok())
                .unwrap_or_else(|| {
                    eprintln!("Invalid sidebar settings, using defaults.");
                    SidebarSettings::default()
                }),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!("Couldn't read sidebar settings: {error}");
                }
                SidebarSettings::default()
            }
        };
        Self {
            path,
            value,
            revision: 0,
        }
    }

    pub fn save(&mut self, value: SidebarSettings) -> io::Result<()> {
        let temporary = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let result =
            write_settings(&temporary, &value).and_then(|()| fs::rename(&temporary, &self.path));
        if let Err(error) = result {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        self.value = value;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn directory(&self) -> &Path {
        self.path
            .parent()
            .expect("settings file has an application data directory")
    }
}

fn write_settings(path: &Path, settings: &SidebarSettings) -> io::Result<()> {
    let mut file = File::create(path)?;
    serde_json::to_writer_pretty(&mut file, settings)?;
    file.write_all(b"\n")?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ranges_and_independent_shortcuts() {
        let mut settings = SidebarSettings {
            edge_width: 33,
            ..SidebarSettings::default()
        };
        assert_eq!(settings.validate(), Err("range"));
        settings.edge_width = 32;
        settings.shortcuts[1] = settings.shortcuts[0];
        assert_eq!(settings.validate(), Err("duplicate"));
        settings.shortcuts[1] = None;
        assert_eq!(settings.validate(), Ok(()));
    }

    #[test]
    fn omitted_fields_use_the_phase_three_defaults() {
        let settings =
            serde_json::from_str::<SidebarSettings>(r#"{"behavior":{"pinned":true}}"#).unwrap();
        assert!(settings.behavior.pinned);
        assert!(settings.behavior.auto_hide);
        assert_eq!(settings.enter_delay, SidebarSettings::default().enter_delay);
    }

    #[test]
    fn replaces_existing_configuration_and_retains_pin_and_auto_hide() {
        let home = std::env::temp_dir().join(format!("ente-prefs-test-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let path = home.join("sidebar-settings.json");
        fs::write(&path, "unreadable").unwrap();
        let mut store = Store::load(path.clone());
        assert_eq!(store.value, SidebarSettings::default());
        let mut settings = store.value.clone();
        settings.display = Choice::Specific("monitor:stored-device".into());
        settings.behavior.pinned = true;
        settings.behavior.auto_hide = false;
        settings.enter_delay = 675;
        store.save(settings.clone()).unwrap();
        assert_eq!(Store::load(path.clone()).value, settings);
        fs::remove_file(path).unwrap();
        fs::remove_dir(home).unwrap();
    }
}
