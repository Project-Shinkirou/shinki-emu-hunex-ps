use shinki_emu_formats::psp::{Button, Pad};

/// Only the contexts observed in ULJM-05889. No save writes happen here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    NewSlot,
    ReplaceSlot,
    LoadSlot,
    ReplaceSystem,
    LoadSystem,
    Reinstall,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Pending,
    Accept,
    Decline,
    Unobserved,
}
pub struct Confirmation {
    prompt: Prompt,
    yes: bool,
}
impl Confirmation {
    pub fn open(prompt: Prompt) -> Self {
        Self {
            prompt,
            yes: matches!(prompt, Prompt::ReplaceSystem),
        }
    }
    pub(crate) fn prompt(&self) -> Prompt {
        self.prompt
    }
    pub fn yes_selected(&self) -> bool {
        self.yes
    }
    /// Consume SDK edge events. Keep unknown inputs visible to the caller.
    pub fn input(&mut self, pad: &Pad) -> Decision {
        match pad.pressed {
            0 => Decision::Pending,
            n if n == Button::Left as u32 => {
                self.yes = !self.yes;
                Decision::Pending
            }
            n if self.prompt != Prompt::Reinstall && n == Button::Right as u32 => {
                self.yes = !self.yes;
                Decision::Pending
            }
            n if self.prompt != Prompt::Reinstall && n == Button::Cross as u32 => Decision::Decline,
            n if n == Button::Circle as u32 => {
                if self.yes {
                    Decision::Accept
                } else {
                    Decision::Decline
                }
            }
            _ => Decision::Unobserved,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_prompt_edges() {
        for prompt in [
            Prompt::NewSlot,
            Prompt::LoadSlot,
            Prompt::ReplaceSystem,
            Prompt::Reinstall,
        ] {
            let mut c = Confirmation::open(prompt);
            let default = prompt == Prompt::ReplaceSystem;
            assert_eq!(c.yes_selected(), default);
            let mut pad = Pad::default();
            for _ in 0..2 {
                pad.update(Button::Left as u32, [0, 0]);
                assert_eq!(c.input(&pad), Decision::Pending);
            }
            assert_eq!(c.yes_selected(), !default);
            pad.clear();
            pad.update(Button::Circle as u32, [0, 0]);
            assert_eq!(
                c.input(&pad),
                if default {
                    Decision::Decline
                } else {
                    Decision::Accept
                }
            );
        }
    }
}
