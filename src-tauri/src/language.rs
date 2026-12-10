use std::{fs, io, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    English,
    SimplifiedChinese,
}

impl Language {
    pub fn tag(self) -> &'static str {
        match self {
            Self::English => "en-US",
            Self::SimplifiedChinese => "zh-CN",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "en-US" => Some(Self::English),
            "zh-CN" => Some(Self::SimplifiedChinese),
            _ => None,
        }
    }
}

pub struct Preferences {
    path: PathBuf,
    language: Language,
}

impl Preferences {
    pub fn load(path: PathBuf) -> Self {
        let language = fs::read_to_string(&path)
            .ok()
            .and_then(|value| Language::parse(&value))
            .unwrap_or_default();
        Self { path, language }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn select(&mut self, language: Language) -> io::Result<bool> {
        if self.language == language {
            return Ok(false);
        }

        let temporary = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let result =
            fs::write(&temporary, language.tag()).and_then(|()| fs::rename(&temporary, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
        self.language = language;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_two_supported_language_tags() {
        for language in [Language::English, Language::SimplifiedChinese] {
            assert_eq!(Language::parse(language.tag()), Some(language));
        }
        assert_eq!(Language::parse("ja-JP"), None);
        assert_eq!(Language::parse(" \n"), None);
    }

    #[test]
    fn saves_and_replaces_the_language_preference() -> io::Result<()> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("ente-web-language-{}-{id}", std::process::id()));
        fs::create_dir(&root)?;
        let path = root.join("web-language.txt");
        let mut preferences = Preferences::load(path.clone());
        assert_eq!(preferences.language(), Language::English);
        assert!(preferences.select(Language::SimplifiedChinese)?);
        let mut preferences = Preferences::load(path.clone());
        assert_eq!(preferences.language(), Language::SimplifiedChinese);
        assert!(preferences.select(Language::English)?);
        assert_eq!(
            Preferences::load(path.clone()).language(),
            Language::English
        );
        fs::remove_file(path)?;
        fs::remove_dir(root)
    }
}
