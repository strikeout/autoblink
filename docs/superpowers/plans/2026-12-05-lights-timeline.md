# Lights Timeline Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One phrase × tier rule table drives the console notes and the box moves, and the Lights tab shows the rules on a track timeline.

**Architecture:** A scene row gets an optional tier, and an autopilot move gets an optional phrase. The autopilot gives its tier to the scene engine, so the console notes follow the energy. The autopilot programs go away. The page replaces the Scenes and Autopilot panels with a timeline, a rule editor and a rule table, and moves Box DMX to a new Rig tab.

**Tech Stack:** Rust (core crates, host on tokio, ESP32 firmware on ESP-IDF std), one HTML page without a build step.

**Spec:** `docs/superpowers/specs/2026-12-05-lights-timeline-design.md`. Mockups: `.context/mockups/2a-edit.png`, `2b-guess.png`, `2c-mic.png`, `4-phone.png`.

## Global Constraints

- Version 1.43.0 in `Cargo.toml` (`[workspace.package]`) and `esp32/Cargo.toml`. Another branch uses 1.42.0.
- No serde struct of the firmware gets an `f32` field. Use `f64` or an integer.
- The status message stays a `Serialize` struct. Do not build a `serde_json::Value` tree.
- The firmware image must stay below the slot of 1 966 080 bytes (1.40.1: 1 860 624 bytes).
- `MAX_COMMAND_LEN` of `scenes_set` on the box: 8192 bytes.
- A scene row with a tier holds at most 8 presets. A row without a tier keeps 16.
- `MAX_MOVES` = 32. The move mask stays a `u32`.
- Keep `Out::Program` and `mapper::program_change`. The host phrase program change (`midi.program`) uses them.
- A stored show with `auto.programs` or `auto.channel` must still load.
- Code prose (comments, errors, logs), AGENTS.md and commit bodies are in ASD-STE100.
- Before each push: `sh scripts/check.sh --esp32`.

## Review Focus

1. **An old `scenes.json` or NVS `scenes` blob without `tier` fields** must load and play as before in Manual and as the last fallback in Autopilot. Test: Task 1 `old_rows_without_tier_still_fire`.
2. **A pin from the phone during a phrase** must not change the console scene before the next phrase (latched tier). Test: Task 1 `tier_change_inside_a_phrase_waits_for_the_next_phrase`.
3. **A show with only "Any phrase" moves** (every migrated show) must keep each target moving when one cell gets one move for one target. Test: Task 2 `cell_move_replaces_only_its_target`.
4. **A full rule table** (18 tier rows at 8 presets, 4 overlay rows, 6 tierless rows, 32 labels, 16 extras) must fit `MAX_COMMAND_LEN`. Test: Task 1 `full_table_fits_the_command_limit`.
5. **The autopilot turns off while a scene note is held.** The console note must stay, and the box scene layers must come back only at the next fire. Test: Task 5 `autopilot_keeps_the_scene_notes_and_mutes_the_scene_dmx`.

---

### Task 1: Scene rows with a tier

**Files:**
- Modify: `crates/autoblink-core-midi/src/scenes.rs`, `crates/autoblink-core-midi/src/lib.rs`
- Create: `crates/autoblink-core-midi/src/tier.rs`
- Modify: `crates/autoblink-core-dmx/src/auto.rs` (remove `Tier`, `CALM_BELOW`, `PEAK_FROM`; add `pub use autoblink_core_midi::tier::*;`)
- Modify: `crates/autoblink-core-ui/src/screen.rs:299` (call `row_for(ev, None)`)
- Modify: `Row` literals in `host/src/midi/mapper.rs` tests (add `tier: None`)

**Interfaces:**
- Produces: `autoblink_core_midi::tier::{Tier, CALM_BELOW, PEAK_FROM}` with `Tier::of`, `Tier::contains`, `Tier::ALL`, and `Tier::below(self) -> Option<Tier>` (Peak → Groove → Calm → None).
- Produces: `Row::tier: Option<Tier>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`).
- Produces: `ScenesConfig::row_for(&self, event: Event, tier: Option<Tier>) -> Option<&Row>`. For a phrase event (`Event::bucket` events) and `Some(t)`: (event, t), then each `below()`, then (event, None). For any other event, or `None`: (event, None) only. `row(event)` stays as `row_for(event, None)`.
- Produces: `SceneInput::tier: Option<Tier>`, `SceneStatus::tier: Option<Tier>` (the tier of the row of the current scene).
- Produces: `pub const MAX_TIER_ROW_PRESETS: usize = 8;`

- [ ] **Step 1: Write the failing tests** in the `scenes.rs` test module:
  - `tier_row_wins_over_the_row_without_tier`: rows (Drop, None) → preset 1, (Drop, Peak) → preset 5. Input with `tier: Some(Peak)` and a Drop phrase. Assert the note of preset 5 goes out.
  - `missing_tier_falls_back_to_the_lower_tier_then_to_no_tier`: rows (Drop, Calm) → 2, (Drop, None) → 1. Tier Groove gives preset 2. With only (Drop, None), tier Peak gives preset 1.
  - `manual_ignores_tier_rows`: rows (Drop, Peak) → 5 only. `tier: None` gives no note.
  - `overlays_ignore_the_tier`: row (Downbeat, Peak) is dropped by `sanitize`. A (Downbeat, None) row fires with `tier: Some(Peak)`.
  - `old_rows_without_tier_still_fire`: parse `{"enabled":true,"rows":[{"event":"drop","presets":[3]}]}`. Fire Drop with `tier: Some(Groove)` and with `None`. Both send preset 3. Serialize: the JSON has no `"tier"`.
  - `tier_change_inside_a_phrase_waits_for_the_next_phrase`: (Groove, Calm) every 1 bar with presets [1,2]; (Groove, Peak) with [7,8]. Fire Groove with Calm. Change the input tier to Peak, give 2 downbeats. Assert presets 2 then 1 (Calm row). Fire the next Groove phrase: preset 7.
  - `sanitize_keeps_one_row_per_event_and_tier`: two (Drop, Peak) rows and one (Drop, None) row → 2 rows. A (Drop, Peak) row with 12 presets keeps 8. A (Drop, None) row with 12 keeps 12.
  - `full_table_fits_the_command_limit`: build 18 tier rows with 8 presets and holds, 6 tierless phrase rows, 4 overlay rows, 32 labels of 12 chars, 16 extras with labels. `serde_json::to_string` of `{"type":"scenes_set", ...}` is below 8192 bytes.

- [ ] **Step 2: Run** `cargo test -p autoblink-core-midi scenes` — Expected: compile errors for `tier`.

- [ ] **Step 3: Implement.** Create `tier.rs` (move the code and its `tier_bands` test from `auto.rs`). Add `row_for`. Add a field `tier: Option<Tier>` to `Scenes` (the latched tier). Set it from `input.tier` when a phrase row fires (`phrase_key` and the guess path). Every `cfg.row(..)` call in `scenes.rs` becomes `cfg.row_for(.., self.tier)`, including `step_bars` (it iterates rows; select the row by `row_for` for each event instead). Update `sanitize`: dedup by `(event, tier)`, drop a tier row of a non-phrase event, truncate a tier row to `MAX_TIER_ROW_PRESETS`. When the tier changes the row of a cursor, wrap `pos` modulo the new length.

- [ ] **Step 4: Run** `cargo test -p autoblink-core-midi && cargo test -p autoblink-core-dmx && cargo test -p autoblink-core-ui` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "Give a scene row an optional energy tier"`.

### Task 2: Moves with a phrase, per-target fallback

**Files:**
- Modify: `crates/autoblink-core-dmx/src/auto.rs`, `crates/autoblink-core-dmx/src/pilot.rs`

**Interfaces:**
- Consumes: `Tier::below` (Task 1).
- Produces: `Move::phrase: Option<Event>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`). `sanitize` sets a non-bucket phrase to `None`.
- Produces: `MAX_MOVES = 32`.
- Produces: `Pilot::tick` uses the last bucket event of the tick as the phrase for `pick_all(auto, tier, phrase: Option<Event>, out)`.

- [ ] **Step 1: Write the failing tests** in `pilot.rs`:
  - `cell_move_replaces_only_its_target`: moves A (Room, any phrase, Peak), B (Group 0, any phrase, Peak), C (Room, Drop, Peak). A Drop at Peak gives the mask C|B. A Groove at Peak gives A|B.
  - `phrase_move_falls_back_to_lower_tier`: move D (Room, Drop, Calm) and E (Room, any phrase, Peak). A Drop at Peak gives D.
  - `drop_uses_the_real_tier`: move F (Room, Drop, Groove), G (Room, Drop, Peak). A Drop while the tier is Groove gives F and `Action::Hit`.
  - `repick_keeps_the_last_phrase`: after a Drop, a repick after 64 beats without events uses phrase Drop.
  - In `auto.rs`: `move_phrase_round_trip` (a move with `"phrase":"drop"` round-trips; a move without it serializes without `phrase`) and `sanitize_drops_a_non_bucket_phrase` (`"phrase":"beat"` → `None`).

- [ ] **Step 2: Run** `cargo test -p autoblink-core-dmx pilot` — Expected: FAIL.

- [ ] **Step 3: Implement.** For each distinct target in `auto.moves`, build the candidates with the first non-empty set: (target, phrase, tier), (target, phrase, each `below()` tier), (target, no phrase, tier). Use the existing `pick` and `move_hist[key]`. Delete `pick_tier = Peak` for a Drop; pass the real tier. The `faster` and drop sequence code stays.

- [ ] **Step 4: Run** `cargo test -p autoblink-core-dmx` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "Give an autopilot move an optional phrase"`.

### Task 3: Remove the autopilot programs

**Files:**
- Modify: `crates/autoblink-core-dmx/src/{auto,pilot,lights,show}.rs`
- Modify: `esp32/src/midi.rs:456-577`, `esp32/src/dmx.rs:191-217`
- Modify: `host/src/midi/autopilot.rs`, `host/src/dmx.rs:111-138`

**Interfaces:**
- Removes: `Program`, `Auto::programs`, `Auto::channel`, `MAX_PROGRAMS`, `Action::Program`, `PilotStatus::program`, `AutoStatus::program`, `prog_hist`, `prog_plays`, `last_program`.
- `pick` scratch arrays use `MAX_MOVES`.

- [ ] **Step 1: Write the failing test** in `auto.rs`: `old_show_with_programs_loads` — `Show::from_json(br#"{"fixtures":[],"auto":{"on":true,"channel":3,"programs":[{"pc":1,"name":"a","color":[1,2,3],"spot":5}]}}"#)` gives `auto.on == true`, and its JSON has no `programs` and no `channel`.
- [ ] **Step 2: Run** `cargo test -p autoblink-core-dmx old_show_with_programs_loads` — Expected: FAIL (the JSON keeps `programs`).
- [ ] **Step 3: Implement.** Delete the items above and every use (see the list in the spec, section "Removal of the programs"). Delete the program tests in `pilot.rs` (`picks_program_of_tier_on_phrase_change`, `never_repeats_last_two`, `prefers_least_played`, `pick_small_lists`, `nearest_program_when_tier_empty`) and rewrite `tiered()` with moves only. Keep `pick` tests by moving them to move candidates. Update the doc of `Fixture::console` in `show.rs:61`.
- [ ] **Step 4: Run** `cargo test --locked` and `cd esp32 && cargo build --release` (after `. ~/export-esp.sh`) — Expected: PASS and a build.
- [ ] **Step 5: Commit** — `git commit -m "Remove the console programs of the autopilot"`.

### Task 4: Shared tier and the energy curve of tonight

**Files:**
- Modify: `crates/autoblink-core-dmx/src/pilot.rs`, `crates/autoblink-core-dmx/src/night.rs`
- Modify: `esp32/src/dmx.rs` (`AutoStatus`), `host/src/dmx.rs` (`AutoStatus`)

**Interfaces:**
- Produces: `Pilot::tier_now(&self, bpm: f64, track_energy: Option<u8>) -> Option<Tier>`. It gives `None` before the first tick. It gives the pin, else `follow(self.tier, night.spot(raw_energy(bpm, track_energy)))`. It does not change the pilot.
- Produces: `Night::spots(&self) -> [u8; 32]`, entry `b` = `self.spot(8 * b + 4)`.
- Produces: `PilotStatus::spots: [u8; 32]` (updated in `tick` once each second). `AutoStatus::spots: [u8; 32]` in the status JSON as `auto.spots`.

- [ ] **Step 1: Write the failing tests:**
  - `night.rs` `spots_follow_spot`: a fresh `Night` gives `spots()[b] == spot(8*b+4)` for each `b`, and the array rises.
  - `pilot.rs` `tier_now_matches_the_next_phrase_tier`: tick at spot 50 (Groove). Then raise the BPM so the spot is 90. `tier_now` gives Peak. The next phrase tick gives `Action::Energy { tier: Peak, .. }`. With a pin to Calm, `tier_now` gives Calm.
- [ ] **Step 2: Run** `cargo test -p autoblink-core-dmx` — Expected: FAIL.
- [ ] **Step 3: Implement** the three items. Make `follow` and `raw_energy` the single source; `tick` and `tier_now` call the same code.
- [ ] **Step 4: Run** `cargo test --locked` — Expected: PASS.
- [ ] **Step 5: Commit** — `git commit -m "Give the scenes the tier of the autopilot and send the energy curve of tonight"`.

### Task 5: Both drivers on the box and the host

**Files:**
- Modify: `esp32/src/midi.rs` (module doc `:13-17`, `:158-236`, `:380-430`, `Autopilot` `:456-577`)
- Modify: `host/src/midi/mapper.rs:1163-1230`, `:1511-1548`; `host/src/midi/autopilot.rs`
- Modify: `crates/autoblink-core-dmx/src/lights.rs` (add `clear_scenes`), `esp32/src/dmx.rs` and `host/src/dmx.rs` (new message)

**Interfaces:**
- Consumes: `Pilot::tier_now`, `SceneInput::tier`.
- Produces: `Autopilot::tier_now(&self, bpm, track_energy) -> Option<Tier>` on the box and `HostPilot::tier_now` on the host, `None` while `auto.on` is false.
- Produces: `DmxMsg::ClearScenes` on box and host. `Lights::clear_scenes(&mut self)` ends every scene layer.

Rules (spec, section "Who drives"):
- The `quiet` flag now mutes only the scene DMX messages (`On`, `Off`, `Fired`). The MIDI notes of the scenes always go out.
- At the take-over edge, send `DmxMsg::ClearScenes`. Do not call `release_all`.
- Before `scenes.beat` and `scenes.update`, set `input.tier = pilot.tier_now(bpm, energy)` (energy from `pilot_facts` / `autopilot::facts`).
- On the host without a pilot (no `artnet_target`), `tier` is `None`.

- [ ] **Step 1: Rewrite the host test** `autopilot_mutes_the_scene_output_and_sends_its_own_actions` (`mapper.rs:413`) as `autopilot_keeps_the_scene_notes_and_mutes_the_scene_dmx`: with `auto.on`, a Drop row (Drop, Peak) sends `note_on(0,5,127)` when the tier is Peak, and no `DmxMsg::On`/`Fired` goes out. Turn the autopilot off: no note off goes out for the held note. Add `take_over_clears_the_scene_layers`: the edge sends `DmxMsg::ClearScenes` and no note off.
- [ ] **Step 2: Add** `lights.rs` test `clear_scenes_ends_the_layers`: after `on(3)` and `fired(..)`, `clear_scenes` leaves no scene layer.
- [ ] **Step 3: Run** `cargo test -p autoblink-host mapper && cargo test -p autoblink-core-dmx lights` — Expected: FAIL.
- [ ] **Step 4: Implement** on the host, then the same change on the box. Update the comments that state the old rule (list in the spec research: `esp32/src/midi.rs:13-17, :161, :194-196, :508-509, :539-541`, `esp32/src/dmx.rs:165`, `host/src/midi/autopilot.rs:3-4, :118-119`, `mapper.rs:1184, :1520-1521`, `scenes.rs:914`, `lights.rs:169-170`).
- [ ] **Step 5: Run** `cargo test --locked` and the firmware build — Expected: PASS.
- [ ] **Step 6: Commit** — `git commit -m "Let the scene engine send its notes while the autopilot drives"`.

### Task 6: Energy profile and guess spans on the waveform route

**Files:**
- Modify: `crates/autoblink-core-midi/src/guess.rs`
- Modify: `host/src/web/mod.rs:388-450` (`WaveformBody`), `esp32/src/webui.rs:775-827` (`write_waveform`), `esp32/src/webui.rs:59-60` (`MAX_COMMAND_LEN` = 8192)

**Interfaces:**
- Produces: `DropGuess::profile(&self) -> &[u8]`.
- Produces: `DropGuess::spans(&self) -> Vec<(Event, usize, usize)>`: runs of equal `bucket_at` over the columns (start column, end column exclusive), with `prev` carried along for the hysteresis.
- Produces: route JSON fields `energy: [u8]` (always when a guess exists) and `guess: [{kind, start, end}]` in ms (only for a track without phrases). `kind` is the lower-case event name (`"drop"`). ms = column × `track_len_ms` / profile length.

- [ ] **Step 1: Write the failing tests:** `guess.rs` `spans_cover_the_track_without_gaps` (spans are contiguous from 0 to `profile().len()`, and a synthetic preview with a loud middle has a Drop span); `host/src/web/mod.rs` extend `waveform_route_gives_the_overview_of_a_deck` to assert `json["energy"]` is an array and `json["guess"]` is absent for a track with phrases, and add `waveform_route_gives_the_guess_without_phrases`.
- [ ] **Step 2: Run** `cargo test -p autoblink-core-midi guess && cargo test -p autoblink-host waveform` — Expected: FAIL.
- [ ] **Step 3: Implement.** On the box, write the arrays in chunks like `preview`. Measure the heap of `GET /waveform` with `/mem` later (Task 11).
- [ ] **Step 4: Run** the tests and the firmware build — Expected: PASS.
- [ ] **Step 5: Commit** — `git commit -m "Send the energy profile and the guessed phrases with the waveform"`.

### Task 7: Page — Rig tab and the removal of the old autopilot views

**Files:**
- Modify: `webui/index.html` (nav `:443`, `p-dmx` `:543`, `MODES` `:3141`, `modeOn` `:3142-3152`, autopilot JS `:2057-2335`)

- [ ] **Step 1: Implement.** Add `<a href="#rig">Rig</a>` after Lights. Set `data-mode="rig"` on `p-dmx` and open it by default. `#setup` still opens Lights. Delete `apViews`, `apCurve`, `apLists`, `apChip`, `apNewProgram`, the program branch of `renderAutoForm`, `renderAutoSet` (it held only the program channel and tier colours; keep the tier colours in the rule table header in Task 8), the `.ac` CSS, and every `a.program` read (`apKey` `:763`, `renderAutoLive`). `apFix` deletes `programs` and `channel`.
- [ ] **Step 2: Verify.** Run `cargo run -p autoblink-host -- --web-bind 127.0.0.1:11111`. Open `http://127.0.0.1:11111/#rig` and `#lights` in headless Chrome (`--screenshot`). Expected: the Rig tab shows Box DMX; the browser console has no error (`--enable-logging=stderr --v=0`, grep `Uncaught`).
- [ ] **Step 3: Commit** — `git commit -m "Move Box DMX to the Rig tab and remove the program views"`.

### Task 8: Page — rule table and rule editor

**Files:**
- Modify: `webui/index.html` (Scenes JS `:1311-1833`, `p-scenes` `:518-541`, `p-auto` `:509-516`, driver bar `:3095-3137`)

**Interfaces:**
- Produces JS: `sceneRow(ev, tier)` and the draft key `ev + '|' + (tier || '')`; `sceneSave()` sends every row of every (event, tier); `ruleCell(ev, tier)` returns `{rows: Row|null, rowFrom: tier|null|'every', moves: [idx], movesFrom: ...}` with the same fallback as Tasks 1 and 2; `selCell = {ev, tier}`; `renderRules()`, `renderRuleEditor()`.

Layout (mockup `2a-edit.png`, spec "Page" items 3 to 6):
- The table has rows Intro…Outro, columns Calm, Groove, Peak, Every tier, an "On top" row (Beat, Downbeat, Phrase change, Fill rows without tier) and an "Any phrase" row (moves without phrase, by tier).
- A cell shows scene chips (solid) and move chips (outlined, red for strobe and blackout shapes). An inherited part is dimmed with "from Groove" or "from Every tier". `status.scene.row` + `status.scene.tier` give the NOW badge.
- The editor reuses `sceneRowView` controls (order, advance, gate, decay, holds) for the cell row and `moveEditor` for a move. "+ target · effect" calls `apNewMove` with `phrase` and the tier mid spot. For an inherited cell it shows "Edit the X rule" and "Make a rule for Y" (copies the row and the moves into the cell).
- The palette and the drop sequence (`renderAutoDrop`) stay below the table. A preset dropped on a cell adds it to the row of that cell.
- In Manual (`drvNow() === 'manual'`), only the Every tier column shows, and the move parts hide.
- Remove the `#scpaused` hint and the "rows are paused" text.

- [ ] **Step 1: Implement** the table, the editor and the save path.
- [ ] **Step 2: Verify** with the host as in Task 7. Load a `scenes.json` with old rows (copy one into the config folder) and check that the Every tier column shows them. Add a preset to (Drop, Peak), reload, and check `scenes.json` holds `"tier":"peak"`. Screenshot `.context/verify/8-rules.png`.
- [ ] **Step 3: Commit** — `git commit -m "Show the rules as one table of phrases and energy tiers"`.

### Task 9: Page — timeline

**Files:**
- Modify: `webui/index.html` (`waveFor` `:964-982`, new `renderTimeline()`)

**Interfaces:**
- Consumes: route fields `energy`, `guess` (Task 6), status `auto.spots`, `auto.tier`, `auto.pinned` (Task 4), `ruleCell` (Task 8).
- Produces JS: `waves.get(deck).energy`, `.guess`; `forecast(phrases, energy, lenMs, bpm, spots, startTier) -> [tier]`.

Forecast (spec "Status and routes" item 4):
```js
// raw = round((clamp((bpm-90)/60*255,0,255) + energy[col]) / 2); spot = spots[raw >> 3];
// tier = follow(prev, spot) with HYSTERESIS 4, CALM_BELOW 34, PEAK_FROM 80; a pin wins.
```
- Lanes: Energy (SVG path of `energy`), Tier, Phrase (rekordbox phrases or hatched `guess`), Console scene, Box adds. Blocks are DOM elements positioned in %.
- The playhead comes from `deck.playhead_ms / track_len_ms`. The past blocks use the recorded tier (the page keeps `{phraseIdx: tier}` per track from `auto.tier`).
- A click on a block sets `selCell`. Blocks with the same source cell get an outline.
- A strip under the lanes shows the other deck with phrases and forecast tiers.
- Without a playing deck and with `status.mic` locked: a history of the last 72 bars from `scene.phrase` and `auto.tier`, NOW at the right edge, the future hatched. A time before the first Break is a block without a phrase.
- Hide the Tier lane and the Box adds lane in Manual.

- [ ] **Step 1: Implement.**
- [ ] **Step 2: Verify** against the box with real data: `python3 -m http.server 8000 -d webui`, open `http://localhost:8000/index.html?box=autoblink.local#lights` while a track plays. Expected: the lanes line up with the deck waveform phrases, and NOW moves. If the box is not reachable, use a JS fixture injected through the console (`onStatus(fake)`) and screenshot `.context/verify/9-timeline.png`.
- [ ] **Step 3: Commit** — `git commit -m "Show the rules on a timeline of the playing track"`.

### Task 10: Page — now strip and phone screen

**Files:**
- Modify: `webui/index.html` (`#aplive` / `renderAutoLive` `:2102-2122`, `#lvs` `:454-459`)

- [ ] **Step 1: Implement** the now strip of the mockup: driver, phrase (`scene.phrase`, "(guess)" when `scene.guessed`), tier and spot meter, console scene (preset name of `scene.row`/`scene.step`), box effects (`auto.moves` mask), pin segment, BLACKOUT, STROBE, FOG (reuse the handlers of `#live` and `#lvs`). The phone screen gets the card above its buttons (mockup `4-phone.png`).
- [ ] **Step 2: Verify** with screenshots at 1600×900 and 390×844. Expected: no overflow at 390 px.
- [ ] **Step 3: Commit** — `git commit -m "Show the current rule in the now strip and on the phone screen"`.

### Task 11: Version, docs, firmware checks

**Files:**
- Modify: `Cargo.toml`, `esp32/Cargo.toml`, `Cargo.lock`, `esp32/Cargo.lock` (1.43.0), `AGENTS.md` (lines named in the spec research: `:72, :236, :252, :283-:316`)

- [ ] **Step 1:** Set 1.43.0. Rewrite the AGENTS.md lines about programs, "One driver at a time", the take-over edge, the status field `auto`, the Lights tab order, and add the Rig tab, `auto.spots`, the waveform `energy` and `guess` fields, the tier rows and `MAX_COMMAND_LEN` 8192. Check with the STE checker.
- [ ] **Step 2: Run** `sh scripts/check.sh --esp32` — Expected: format, clippy, tests and both firmware builds pass.
- [ ] **Step 3: Measure** the app size: `ls -l esp32/target/xtensa-esp32-espidf/release/autoblink-esp32` is not the image; use `espflash save-image --chip esp32 <elf> /tmp/app.bin && ls -l /tmp/app.bin`. Expected: below 1 966 080 bytes. Write the number into AGENTS.md next to the other sizes.
- [ ] **Step 4:** Run `graphify update .`.
- [ ] **Step 5: Commit** — `git commit -m "Release 1.43.0 with the rule table and the track timeline"`.
- [ ] **Step 6 (needs the box, after approval of the owner):** `sh scripts/ota-push.sh`, then `curl http://autoblink.local/mem` with the page open and a full rule table saved. Record the heap low point in AGENTS.md.
