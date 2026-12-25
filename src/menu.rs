use crate::confirmation::{Confirmation, Decision, Prompt};
use shinki_emu_formats::psp::{Button, Pad};

/// The controller emits requests. Only the caller can complete an I/O operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Save(usize),
    Load(usize),
    SaveSystem,
    LoadSystem,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Story,
    TitleSystemLoad,
    Menu(usize),
    Slots { load: bool, row: usize },
    EmptySlot(usize),
    Confirm(Request),
    Pending(Request),
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Idle,
    Changed,
    Submit(Request),
    Unknown,
}
pub struct Controller {
    screen: Screen,
    confirm: Option<Confirmation>,
    from_title: bool,
}
impl Controller {
    pub(crate) fn from_title(&self) -> bool {
        self.from_title
    }

    pub(crate) fn confirm_title_load() -> Self {
        Self {
            screen: Screen::Confirm(Request::LoadSystem),
            confirm: Some(Confirmation::open(Prompt::LoadSystem)),
            from_title: true,
        }
    }

    pub fn title_system_load() -> Self {
        Self {
            screen: Screen::TitleSystemLoad,
            confirm: None,
            from_title: true,
        }
    }
    /// Abandon a pending operation without claiming a successful restore.
    pub fn abort(&mut self, request: Request) -> bool {
        if self.screen != Screen::Pending(request) {
            return false;
        }
        self.screen = self.back(request);
        true
    }
    pub fn story() -> Self {
        Self {
            screen: Screen::Story,
            confirm: None,
            from_title: false,
        }
    }
    /// The caller supplies the selected row from the profile; no timestamp guess.
    pub fn continue_game(row: usize) -> Option<Self> {
        (row < 8).then_some(Self {
            screen: Screen::Slots { load: true, row },
            confirm: None,
            from_title: true,
        })
    }
    pub fn screen(&self) -> Screen {
        self.screen
    }
    pub fn selected_yes(&self) -> Option<bool> {
        self.confirm.as_ref().map(Confirmation::yes_selected)
    }
    pub(crate) fn prompt(&self) -> Option<Prompt> {
        self.confirm.as_ref().map(Confirmation::prompt)
    }
    fn back(&self, request: Request) -> Screen {
        match request {
            Request::SaveSystem => Screen::Menu(3),
            Request::LoadSystem if !self.from_title => Screen::Menu(4),
            Request::LoadSystem => Screen::TitleSystemLoad,
            Request::Save(row) => Screen::Slots { load: false, row },
            Request::Load(row) => Screen::Slots { load: true, row },
        }
    }
    /// Resolve a pending slot against an already opened profile. The resolver
    /// builds a complete replacement before the current session is touched.
    /// No snapshot format or PSP file access is assumed here.
    pub fn restore<T, E>(
        &mut self,
        row: usize,
        live: &mut T,
        resolve: impl FnOnce(usize) -> Result<T, E>,
    ) -> Result<bool, E> {
        let request = Request::Load(row);
        if self.screen != Screen::Pending(request) {
            return Ok(false);
        }
        match resolve(row) {
            Ok(next) => {
                *live = next;
                Ok(self.finish(request))
            }
            Err(error) => {
                self.abort(request);
                Err(error)
            }
        }
    }
    pub fn complete(&mut self, done: Request) -> bool {
        !matches!(done, Request::Load(_)) && self.finish(done)
    }
    fn finish(&mut self, done: Request) -> bool {
        if self.screen != Screen::Pending(done) {
            return false;
        }
        self.screen = match done {
            Request::Load(_) => Screen::Story,
            _ => self.back(done),
        };
        true
    }
    pub fn input(&mut self, pad: &Pad, occupied: impl FnOnce(usize) -> bool) -> Outcome {
        use Screen::*;
        let k = pad.pressed;
        if k == 0 || matches!(self.screen, Pending(_)) {
            return Outcome::Idle;
        }
        let ok = k == Button::Circle as u32;
        let down = k == Button::Down as u32;
        let up = k == Button::Up as u32;
        let cancel = k == Button::Cross as u32;
        self.screen = match self.screen {
            TitleSystemLoad if ok => {
                self.confirm = Some(Confirmation::open(Prompt::LoadSystem));
                Confirm(Request::LoadSystem)
            }
            Story if k == Button::Triangle as u32 => {
                self.from_title = false;
                Menu(0)
            }
            Menu(_) if cancel || k == Button::Triangle as u32 => Story,
            Menu(6) if ok => Story,
            Menu(i) if down => Menu((i + 1) % 7),
            Menu(i) if up => Menu((i + 6) % 7),
            Menu(i @ 0..=1) if ok => Slots {
                load: i == 1,
                row: 0,
            },
            Menu(3) if ok => {
                self.confirm = Some(Confirmation::open(Prompt::ReplaceSystem));
                Confirm(Request::SaveSystem)
            }
            Menu(4) if ok => {
                self.confirm = Some(Confirmation::open(Prompt::LoadSystem));
                Confirm(Request::LoadSystem)
            }
            Slots { load, .. } if cancel && !self.from_title => Menu(usize::from(load)),
            Slots { load, row } if down => Slots {
                load,
                row: (row + 1) % 8,
            },
            Slots { load, row } if up => Slots {
                load,
                row: (row + 7) % 8,
            },
            EmptySlot(row) if ok || cancel => Slots { load: true, row },
            Slots { load, row } if ok => {
                let present = occupied(row);
                if load && !present {
                    self.screen = EmptySlot(row);
                    return Outcome::Changed;
                }
                let (request, prompt) = if load {
                    (Request::Load(row), Prompt::LoadSlot)
                } else if present {
                    (Request::Save(row), Prompt::ReplaceSlot)
                } else {
                    (Request::Save(row), Prompt::NewSlot)
                };
                self.confirm = Some(Confirmation::open(prompt));
                Confirm(request)
            }
            Confirm(req) => {
                let Some(c) = self.confirm.as_mut() else {
                    return Outcome::Unknown;
                };
                match c.input(pad) {
                    Decision::Accept => {
                        self.screen = Pending(req);
                        self.confirm = None;
                        return Outcome::Submit(req);
                    }
                    Decision::Decline => {
                        self.confirm = None;
                        self.back(req)
                    }
                    Decision::Pending => return Outcome::Changed,
                    Decision::Unobserved => return Outcome::Unknown,
                }
            }
            _ => return Outcome::Unknown,
        };
        Outcome::Changed
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn press(c: &mut Controller, b: Button, has: bool) -> Outcome {
        let mut p = Pad::default();
        p.update(b as u32, [0, 0]);
        c.input(&p, |_| has)
    }
    #[test]
    fn load_is_transactional() {
        let mut c = Controller::continue_game(0).unwrap();

        press(&mut c, Button::Circle, true);
        assert_eq!(c.selected_yes(), Some(false));
        press(&mut c, Button::Left, true);
        assert_eq!(
            press(&mut c, Button::Circle, true),
            Outcome::Submit(Request::Load(0))
        );
        assert_eq!(press(&mut c, Button::Circle, true), Outcome::Idle);
        assert!(!c.complete(Request::Load(1)));
        assert!(!c.complete(Request::Load(0)));
        let mut live = vec![3, 4];
        assert_eq!(
            c.restore(1, &mut live, |_| -> Result<_, ()> { panic!("wrong slot") }),
            Ok(false)
        );
        assert_eq!(live, [3, 4]);
        assert_eq!(
            c.restore(0, &mut live, |slot| Ok::<_, ()>(vec![slot, 7])),
            Ok(true)
        );
        assert_eq!(live, [0, 7]);
        assert_eq!(c.screen(), Screen::Story);
    }
    #[test]
    fn cancel_save() {
        let mut c = Controller::story();
        for b in [
            Button::Triangle,
            Button::Circle,
            Button::Circle,
            Button::Circle,
        ] {
            press(&mut c, b, false);
        }
        assert_eq!(
            c.screen(),
            Screen::Slots {
                load: false,
                row: 0
            }
        );
        assert_eq!(c.selected_yes(), None);
    }
    #[test]
    fn system_save() {
        let mut c = Controller::story();
        for b in [
            Button::Triangle,
            Button::Down,
            Button::Down,
            Button::Down,
            Button::Circle,
        ] {
            press(&mut c, b, true);
        }
        assert_eq!(c.selected_yes(), Some(true));
        assert_eq!(
            press(&mut c, Button::Circle, true),
            Outcome::Submit(Request::SaveSystem)
        );
        assert!(c.complete(Request::SaveSystem));
        assert_eq!(c.screen(), Screen::Menu(3));
    }

    #[test]
    fn empty_slot_never_submits() {
        assert!(Controller::continue_game(8).is_none());
        let mut c = Controller::continue_game(1).unwrap();
        press(&mut c, Button::Down, false);
        assert_eq!(press(&mut c, Button::Circle, false), Outcome::Changed);
        assert_eq!(c.screen(), Screen::EmptySlot(2));
        press(&mut c, Button::Circle, false);
        assert_eq!(c.screen(), Screen::Slots { load: true, row: 2 });
        assert_eq!(press(&mut c, Button::Up, true), Outcome::Changed);
        assert_eq!(c.screen(), Screen::Slots { load: true, row: 1 });
        let mut c = Controller::continue_game(1).unwrap();
        press(&mut c, Button::Circle, true);
        assert_eq!(c.screen(), Screen::Confirm(Request::Load(1)));
    }

    #[test]
    fn occupied_slot_decline_cancel_and_confirm() {
        let mut c = Controller::story();
        for key in [Button::Triangle, Button::Circle] {
            assert_eq!(press(&mut c, key, true), Outcome::Changed);
        }
        let slots = Screen::Slots {
            load: false,
            row: 0,
        };
        for cancel in [Button::Circle, Button::Cross] {
            assert_eq!(press(&mut c, Button::Circle, true), Outcome::Changed);
            assert_eq!(c.selected_yes(), Some(false));
            if cancel == Button::Cross {
                press(&mut c, Button::Right, true);
                assert_eq!(c.selected_yes(), Some(true));
            }
            assert_eq!(press(&mut c, cancel, true), Outcome::Changed);
            assert_eq!(c.screen(), slots);
        }
        press(&mut c, Button::Circle, true);
        press(&mut c, Button::Right, true);
        assert_eq!(
            press(&mut c, Button::Circle, true),
            Outcome::Submit(Request::Save(0))
        );
        assert!(c.complete(Request::Save(0)));
        assert_eq!(c.screen(), slots);
    }

    #[test]
    fn system_load_default_no() {
        let mut c = Controller::title_system_load();
        press(&mut c, Button::Circle, true);
        assert_eq!(c.selected_yes(), Some(false));
        press(&mut c, Button::Circle, true);
        assert_eq!(c.screen(), Screen::TitleSystemLoad);
    }
    #[test]
    fn failed_restore_does_not_enter_story() {
        let mut c = Controller::continue_game(1).unwrap();
        for b in [Button::Circle, Button::Left, Button::Circle] {
            press(&mut c, b, true);
        }
        assert!(!c.abort(Request::Load(0)));
        assert!(c.abort(Request::Load(1)));
        assert!(!c.complete(Request::Load(1)));
        assert_eq!(c.screen(), Screen::Slots { load: true, row: 1 });
    }

    #[test]
    fn invalid_slot_keeps_previous_state() {
        let mut c = Controller::continue_game(1).unwrap();
        for b in [Button::Circle, Button::Left, Button::Circle] {
            press(&mut c, b, true);
        }
        let mut live = vec![4, 8];
        assert_eq!(c.restore(1, &mut live, |_| Err("invalid")), Err("invalid"));
        assert_eq!(live, [4, 8]);
        assert_eq!(c.screen(), Screen::Slots { load: true, row: 1 });
        assert_eq!(c.restore(1, &mut live, |_| Ok::<_, ()>(vec![1])), Ok(false));
    }
}
