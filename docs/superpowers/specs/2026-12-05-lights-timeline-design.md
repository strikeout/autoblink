# Lights tab: rule table and track timeline (design)

## Context

The rig of the owner is: console → box DMX IN → box DMX OUT → lights. The box also sends MIDI notes to the console. A note selects a scene on the console.

Two systems decide what plays on a phrase today. The Scenes panel maps phrase events to note presets. The Autopilot panel picks console programs and box moves for each energy tier. The owner reports three problems:

- The scenes and the autopilot overlap. It is not clear which one sends what.
- The page does not show what the box does on the playing track.
- The setup is in many panels and forms.

The owner sets up the show at home on a laptop. At the gig, the owner only looks at the page and uses the override buttons.

The approved mockups are in `.context/mockups/` of the workspace: `2a-edit.png`, `2b-guess.png`, `2c-mic.png` and `4-phone.png`. The generator is `.context/mockups/gen2.py`.

## Goals

- One rule table decides the console scene and the box effects. A row is a phrase. A column is an energy tier.
- A timeline shows the rules on the playing track. Its lanes are the energy, the tier, the phrase, the console scene and the box effects.
- The timeline also shows the track on the other deck.
- The timeline works for a track without rekordbox phrases (the drop guess) and without a track (the mic).
- The setup of the lights (patch, groups, positions, idle look) moves to its own tab.

## Non-goals

- Rules for one track. Each rule applies to every track. A click on the timeline edits the general rule.
- Console program changes. The console uses MIDI notes only.
- A new look for the Live, Sync and System tabs.

## Anti-goals

The design fails, even when it works technically, in these cases:

- An existing scene setup stops working after the update.
- The timeline shows a tier or a scene that the box does not play.
- The firmware image does not fit into the OTA slot.

## Approaches

1. **Phrase × energy grid.** One table is the whole page. It is good for the setup. It does not show the playing track.
2. **Track timeline with lanes (chosen).** The lanes show the rules over the loaded track. The rule table is under the timeline. The owner chose this approach.
3. **Rule list.** Each rule is one sentence, and the first rule that matches plays. It gives no overview of the show.

The engine model has two options:

- **A new rule model.** A new `rules` list replaces the scene rows and the autopilot moves. This model needs a full migration and two new engines.
- **Extend the two models (chosen).** A scene row gets an optional tier. An autopilot move gets an optional phrase. The stored data stays valid. Both engines stay.

## Decisions of the owner

- A click on a block or on a cell edits the general rule. There are no layouts for one track.
- Console scenes are MIDI notes only. The autopilot programs and their program changes go away.
- The Tier lane shows a forecast for the coming phrases. The box sends the energy curve of tonight for this.

## Design

### Terms

- **Console scene**: a note preset of the Scenes settings (`first_note` plus the index, or an extra note).
- **Box effect**: an autopilot move (`auto.moves`).
- **Rule**: the console part and the box part of one cell (phrase, tier).
- **Phrase**: a bucket event: Intro, Groove, Build, Drop, Break or Outro.

### Engine: the console part

1. Move `Tier` (with `of`, `contains`, `CALM_BELOW` and `PEAK_FROM`) from `autoblink-core-dmx` into `autoblink-core-midi`. The crate `autoblink-core-dmx` re-exports it.
2. `Row` gets `tier: Option<Tier>`, with a serde default and `skip_serializing_if = "Option::is_none"`. A row without a tier is the "every tier" row.
3. `sanitize` keeps one row for each pair of event and tier.
4. `SceneInput` gets `tier: Option<Tier>`. `None` means Manual: the engine uses only the rows without a tier.
5. When the tier is `Some(t)`, the engine looks for the row of a phrase event in this order. It takes the first row that exists.
   1. (event, t)
   2. (event, each lower tier), down to Calm
   3. (event, none)
6. The overlay rows (Beat, Downbeat, Phrase change, Fill) and the transport rows use only the row without a tier.
7. `SceneStatus` gets `tier: Option<Tier>`: the tier of the row that plays.
8. The cursors stay per event. When the tier changes the row, the cursor wraps to the length of the new row.
9. The engine latches the tier when a phrase row fires. The bar steps and a queued fire after a hold use the latched tier. Thus a pin or a change of the spot takes effect at the next phrase, as the pin does today.
10. A row with a tier holds at most 8 presets. A row without a tier keeps the limit of 16.
11. `MAX_COMMAND_LEN` of `scenes_set` on the box goes from 3072 to 8192 bytes. Measure the heap during a `scenes_set` and the NVS write of the `scenes` key with a full table.

### Engine: the box part

1. `Move` gets `phrase: Option<Event>`, with a serde default. A move without a phrase applies to each phrase of its tier.
2. At a phrase change, `pick_all` picks one move for each target, as today. The fallback works for each target alone.
3. For one target, the candidates are the first set that is not empty, in this order:
   1. The moves of the target with the phrase and the tier.
   2. The moves of the target with the phrase at each lower tier, down to Calm.
   3. The moves of the target without a phrase in the tier.
4. The pick history stays.
5. `MAX_MOVES` goes from 24 to 32. The bit mask is a `u32`, so 32 fits.
6. At a Drop, the pilot uses the real tier, not Peak. The Drop row of each tier sets the hit. The drop sequence (build, blackout, strobe) stays global.

### Engine: one tier for both parts

1. Add `Pilot::tier_now(&self, bpm, track_energy) -> Tier`. It gives the pin, or `follow(current tier, spot)`. It does not change the pilot.
2. The `midi` thread and the host mapper call `tier_now` before `Scenes::update` and `Scenes::beat`. They put the result into `SceneInput::tier` while `show.auto.on` is true.
3. The pilot then computes the same tier in its own tick. It uses the same spot and the same rule.
4. The repick after 64 beats without a phrase event changes the moves and the pilot tier. It does not fire a scene row. The console keeps its scene until the next phrase event.
5. The host has a pilot only while its DMX engine runs (`artnet_target`). Without a pilot, the host gives `tier: None` to the scene engine. Its scenes then play as in Manual.

### Engine: who drives

- Off: `scenes.enabled` is false and `show.auto.on` is false.
- Manual: `scenes.enabled` is true and `show.auto.on` is false. The engine uses only the rows without a tier. The pilot sends no move.
- Autopilot: `show.auto.on` is true. The scene engine sends its notes to the console with the tier. The pilot sends the moves, the energy and the drop sequence.
- While the autopilot is on, the scene engine sends no DMX message (`On`, `Off`, `Fired`). The box frame shows the autopilot frame (`lights.rs`), as today.
- At the take-over edge, the DMX layers of the scenes end. The MIDI notes stay. The engine does not call `release_all` at this edge.

### Removal of the programs

Remove these items:

- `Program`, `Auto::programs`, `MAX_PROGRAMS` and the program pick of the pilot.
- `Action::Program`, `PilotStatus::program` and `AutoStatus::program`.
- The re-send of the program at the turn-on.
- `Auto::channel`, because only the program changes use it.

Keep `Out::Program`. The phrase program change of the host (`midi.program`) uses `program_change` in `mapper.rs`. A stored show with `programs` or `channel` still loads, because serde ignores an unknown field.

### Status and routes

1. `AutoStatus` gets `spots: [u8; 32]`. Entry `b` is `night.spot(8 * b + 4)`. The pilot updates the array once each second, after each sample.
2. The waveform route (`GET /waveform/{deck}`) gets `energy`: the profile of `DropGuess`, one byte for each column, at most 600.
3. The waveform route gets `guess`: the bucket spans of the drop guess, as `{kind, start, end}` in ms. The route sends it only for a track without phrases. `DropGuess` gets a function that gives the runs of equal buckets.
4. The page computes the raw energy of a phrase with the formula of `raw_energy`. It uses the profile at the phrase start and the master BPM. Then `spots[raw >> 3]` gives the spot. The page applies `follow` with the hysteresis of 4, phrase after phrase, from the current tier.

### Page

The Lights tab has these parts, from top to bottom:

1. **Now strip.** It shows the driver, the phrase, the tier, the spot, the console scene and the box effects. It also holds the pin buttons, BLACKOUT, STROBE and FOG. It shows only the current state.
2. **Timeline panel.** It shows the lanes Energy, Tier, Phrase, Console scene and Box adds for the master deck, with the playhead. A deck switch shows the other deck.
   - A block with the same rule as the selected cell gets an outline.
   - A click on a block selects its cell.
   - Under the lanes, a strip shows the phrases and the forecast tiers of the track on the other deck.
3. **Rule editor** (right of the timeline). It edits the selected cell.
   - The console part shows the presets of the row, the order, the advance, the gate and the decay. The fields are the same as in the row editor of today.
   - The box part shows the moves of the cell. It opens `moveEditor` for one move.
   - The button "Test 8 bars" plays the cell.
   - A banner says that the rule plays on every track.
4. **All rules table.** It has the rows Intro, Groove, Build, Drop, Break and Outro. The columns are Calm, Groove, Peak and Every tier. The Every tier column holds the rows without a tier, the last fallback.
   - A cell shows its scene chips and its box effect chips.
   - An empty part shows the part that it takes from a lower tier or from Every tier. The page dims it and adds "from Groove" or "from Every tier".
   - A click on a cell selects that cell. When the cell takes its parts from another cell, the editor says so. The editor then offers two buttons: "Edit the Groove rule" and "Make a rule for Peak". The second button copies the inherited parts into the cell.
   - The outline on the timeline marks the blocks that play the same source cell.
   - The NOW badge marks the cell that plays.
   - An extra row "On top" holds the overlay rows (Downbeat, Fill, Beat). They count for every tier.
   - An extra row "Any phrase" holds the moves without a phrase.
5. **Console scenes palette.** It holds the presets, the channel, the first note and the count. It also holds "One preset at a time", the extra notes and the 💡 looks. The owner drags a preset into a cell.
6. **Drop sequence and safety.** These are the controls of `renderAutoDrop`.

In Manual, the table has one column "Every tier": the rows without a tier. The page hides the box parts and the Tier lane.

For a track without phrases, the Phrase lane shows the `guess` spans hatched, with the label "guess". A banner explains the guess.

Without a playing deck, the page records the phrases and the tiers from the status (`scene.phrase` and `auto.tier`). The mic gives only Break and Drop. The timeline shows the time before the first Break as a block without a phrase. The mic gets no Groove phrase in this change. It shows the last 72 bars with NOW at the right edge. The page hatches the future part.

A new tab **Rig** (`#rig`) holds the Box DMX panel without a change. The old hash `#setup` opens Lights.

The phone screen (`#phone`) shows the phrase, the tier, the energy meter, the console scene and the box effects above its buttons.

These items go away: the views A, B and C, the energy curve view, the program chips and the program form.

### Migration

- A row without a tier stays the "every tier" row. In Autopilot, it is the last fallback. Thus an existing scene setup plays as before.
- A move without a phrase stays in the "Any phrase" row.
- The page drops `auto.programs` and `auto.channel` from the show at the next save.

## Constraints

- The change ships as version 1.43.0 in `Cargo.toml` and `esp32/Cargo.toml`. Another branch uses 1.42.0.
- The firmware image is 1 860 624 bytes in 1.40.1. The slot is 1 966 080 bytes. Measure the size after the change.
- No serde struct of the firmware gets an `f32` field.
- The status message stays a `Serialize` struct.
- `scenes_set` must stay below the new `MAX_COMMAND_LEN` for 18 tier rows, the overlay rows, 32 labels and 16 extra notes.
- The page has no build step. It is one HTML file.

## Left to the builder

- The drawing method of the lanes: DOM blocks or a canvas.
- The size of the page history for the mic view.
- The test names and the split into commits.
