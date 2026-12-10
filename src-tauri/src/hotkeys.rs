use serde::{Deserialize, Serialize};
use windows::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
        UnregisterHotKey,
    },
};

pub const TOGGLE: usize = 0;
pub const PIN: usize = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Shortcut {
    modifiers: u8,
    key: u8,
}

impl Shortcut {
    pub const fn control_alt(key: u8) -> Self {
        Self {
            modifiers: (MOD_ALT.0 | MOD_CONTROL.0) as u8,
            key,
        }
    }

    pub fn valid(self) -> bool {
        let modifiers = self.modifiers as u32;
        modifiers & (MOD_ALT | MOD_CONTROL).0 != 0
            && modifiers & !(MOD_ALT | MOD_CONTROL | MOD_SHIFT).0 == 0
            && matches!(self.key, b'A'..=b'Z' | b'0'..=b'9' | 0x70..=0x7A)
    }

    pub fn label(self) -> String {
        let mut text = String::new();
        for (modifier, label) in [
            (MOD_CONTROL, "Ctrl+"),
            (MOD_ALT, "Alt+"),
            (MOD_SHIFT, "Shift+"),
        ] {
            if self.modifiers as u32 & modifier.0 != 0 {
                text.push_str(label);
            }
        }
        if self.key >= 0x70 {
            text.push_str(&format!("F{}", self.key - 0x70 + 1));
        } else {
            text.push(char::from(self.key));
        }
        text
    }

    pub fn id(self) -> usize {
        // The registration follows the key combination, so two actions can swap keys atomically.
        0x1000 | (usize::from(self.modifiers) << 8) | usize::from(self.key)
    }
}

pub struct Registration(HWND, Shortcut);

impl Registration {
    pub fn register(window: HWND, shortcut: Shortcut) -> Option<Self> {
        // SAFETY: Registration is scoped to a live window on its owning thread.
        unsafe {
            RegisterHotKey(
                Some(window),
                shortcut.id() as i32,
                HOT_KEY_MODIFIERS(shortcut.modifiers.into()) | MOD_NOREPEAT,
                shortcut.key.into(),
            )
        }
        .ok()
        .map(|()| Self(window, shortcut))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: This instance owns the unique combination and ID on its window.
        let _ = unsafe { UnregisterHotKey(Some(self.0), self.1.id() as i32) };
    }
}

pub struct Hotkeys {
    bindings: [Option<Registration>; 2],
}

impl Hotkeys {
    pub fn new(window: HWND, shortcuts: [Option<Shortcut>; 2]) -> Self {
        Self {
            bindings: shortcuts.map(|shortcut| Registration::register(window, shortcut?)),
        }
    }

    pub fn action(&self, id: usize) -> Option<usize> {
        self.bindings.iter().position(|registration| {
            registration
                .as_ref()
                .is_some_and(|registration| registration.1.id() == id)
        })
    }

    pub fn registered(&self) -> [bool; 2] {
        std::array::from_fn(|index| self.bindings[index].is_some())
    }

    pub fn stage(
        &self,
        window: HWND,
        previous: [Option<Shortcut>; 2],
        next: [Option<Shortcut>; 2],
    ) -> Result<[Option<Registration>; 2], &'static str> {
        let mut staged = [None, None];
        for (index, shortcut) in next.into_iter().enumerate() {
            if let Some(shortcut) = shortcut
                && self.action(shortcut.id()).is_none()
                && previous[index] != Some(shortcut)
            {
                staged[index] = Some(Registration::register(window, shortcut).ok_or(
                    if index == TOGGLE {
                        "toggle_conflict"
                    } else {
                        "pin_conflict"
                    },
                )?);
            }
        }
        Ok(staged)
    }

    pub fn commit(&mut self, next: [Option<Shortcut>; 2], mut staged: [Option<Registration>; 2]) {
        self.bindings = std::array::from_fn(|index| {
            let shortcut = next[index]?;
            let existing = self.action(shortcut.id());
            staged[index]
                .take()
                .or_else(|| self.bindings[existing?].take())
        });
    }
}
