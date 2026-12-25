//! Offline VM control-flow audit, not a playthrough. Every path starts at the
//! first record. Presentation events are counted, not rendered or persisted.
use shinki_emu_hunex_ps::{
    game::Game,
    scene::{Bgm, Choices, Event, Machine},
    script::{Branch, Calls, Pc, Variables},
};
use std::{collections::BTreeMap, io, path::PathBuf};

fn main() -> io::Result<()> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or_else(|| io::Error::other("expected plaintext game root"))?,
    );
    let game = Game::load(&root, || false)?;
    let scripts = game.scripts()?;
    let ctx = Branch {
        scripts: &scripts,
        ids: game.scene_ids,
        blocked: false,
        condition: 0,
    };
    let mut todo = vec![Vec::<usize>::new()];
    let mut ends = BTreeMap::new();
    let mut errors = BTreeMap::new();
    let mut paths = 0;
    while let Some(mut path) = todo.pop() {
        paths += 1;
        if paths > 4096 {
            return Err(io::Error::other("path budget exhausted"));
        }
        let mut machine = Machine {
            pc: Pc {
                script: 0,
                offset: 0,
            },
            background: -1,
            bgm: Bgm {
                track: -1,
                volume: 255,
            },
            calls: Calls::default(),
        };
        let mut ordinary = [0; 1200];
        let mut special = [0; 256];
        let mut history = [0; 120];
        let mut choices = Choices::default();
        let mut rows = 0;
        let mut cursor = 0;
        let mut events = 0;
        let mut messages = 0;
        let mut finished = false;
        for _ in 0..500_000 {
            let pc = machine.pc;
            let scene = &game.scenes[pc.script as usize];
            let mut input = false;
            let mut returned = false;
            let mut vars = Variables {
                ordinary: &mut ordinary,
                special: &mut special,
            };
            let result = machine.run_slice(&ctx, scene, &mut vars, &game.backgrounds, |event| {
                events += 1;
                match event {
                    Event::RegisterChoice { value, .. } => {
                        choices.register(value)?;
                        rows += 1;
                    }
                    Event::ShowChoices {
                        destination,
                        history,
                    } => {
                        choices.show(destination, history)?;
                        input = true;
                    }
                    Event::ReturnToMenu => returned = true,
                    Event::Message { .. } => messages += 1,
                    _ => {}
                }
                Ok(())
            });
            if let Err(e) = result {
                *errors.entry(e.to_string()).or_insert(0usize) += 1;
                finished = true;
                break;
            }
            if input {
                if rows == 0 {
                    return Err(io::Error::other("empty choice list"));
                }
                if cursor == path.len() {
                    for row in (1..rows).rev() {
                        let mut other = path.clone();
                        other.push(row);
                        todo.push(other);
                    }
                    path.push(0);
                }
                choices.confirm(path[cursor], &mut ordinary, &mut history)?;
                cursor += 1;
                rows = 0;
            }
            if returned {
                if cursor != path.len() {
                    return Err(io::Error::other("unused choice input"));
                }
                let id = game.scene_ids[pc.script as usize];
                *ends.entry(id).or_insert(0usize) += 1;
                let buttons: String = path.iter().map(|&r| char::from(b'1' + r as u8)).collect();
                println!("input={buttons} return={id} messages={messages} events={events}");
                finished = true;
                break;
            }
        }
        if !finished {
            return Err(io::Error::other("VM invocation budget exhausted"));
        }
    }
    println!("offline paths={paths} terminal_counts={ends:?}");
    for (e, n) in &errors {
        eprintln!("paths={n} {e}");
    }
    if !errors.is_empty() {
        return Err(io::Error::other("VM paths blocked"));
    }
    Ok(())
}
