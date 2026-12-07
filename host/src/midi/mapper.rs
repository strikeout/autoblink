use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::broadcast;

use crate::config::{CcConfig, NoteConfig, SharedConfig};
use crate::dmx::{AutoCtl, DmxMsg, DmxTx};
use crate::midi::activity::{remember, MidiActivity};
use crate::midi::autopilot::{self, HostPilot};
use crate::midi::MidiTransport;
use crate::osc::{Arg, OscOut};
use crate::prolink::beat_listener::BeatEvent;
use crate::prolink::status_listener::StatusEvent;
use crate::state::{BeatSource, SharedState};
use autoblink_core_midi::scenes::{Event, SceneInput, ScenePhrase, Scenes, ScenesConfig};
use autoblink_core_midi::Out;

// ── MIDI byte helpers ─────────────────────────────────────────────────────────

fn note_on(ch: u8, note: u8, vel: u8) -> [u8; 3] {
    [0x90 | (ch & 0x0f), note & 0x7f, vel & 0x7f]
}

fn note_off(ch: u8, note: u8) -> [u8; 3] {
    [0x80 | (ch & 0x0f), note & 0x7f, 0]
}

/// The note off. With `vel0`, it is a note on with velocity 0 (`NoteConfig::off_vel0`).
fn release(ch: u8, note: u8, vel0: bool) -> [u8; 3] {
    if vel0 {
        note_on(ch, note, 0)
    } else {
        note_off(ch, note)
    }
}

fn cc(ch: u8, num: u8, val: u8) -> [u8; 3] {
    [0xB0 | (ch & 0x0f), num & 0x7f, val & 0x7f]
}

pub(super) fn program_change(ch: u8, prog: u8) -> [u8; 2] {
    [0xC0 | (ch & 0x0f), prog & 0x7f]
}

/// Scale a float in [0.0, 1.0] to a 7-bit MIDI value (0–127).
fn scale01(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 127.0).round() as u8
}

/// Map BPM range 60–187 to 0–127.
fn bpm_coarse(bpm: f64) -> u8 {
    ((bpm - 60.0).clamp(0.0, 127.0)) as u8
}

/// Map fractional BPM (0.00–0.99) to 0–127.
fn bpm_fine(bpm: f64) -> u8 {
    let frac = bpm.fract();
    (frac * 127.0).round() as u8
}

/// Map pitch percent (-10.0 … +10.0) to 0–127, centre = 64.
/// Clamps at ±10 % (standard pitch fader range).
fn pitch_cc(pct: f64) -> u8 {
    let normalised = (pct / 10.0 + 1.0) / 2.0; // 0.0–1.0
    scale01(normalised)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{new_shared, Config};
    use crate::midi::test_utils::MockMidiTransport;
    use crate::state::{new_shared as new_shared_state, BeatSource, MasterState};
    use std::time::Duration;

    #[test]
    fn test_program_change_helper() {
        assert_eq!(program_change(2, 11), [0xC2, 11]);
        assert_eq!(program_change(17, 200), [0xC1, 72]);
    }

    fn cdj_at(rekordbox_id: u32, beat_count: u32) -> crate::prolink::packets::CdjStatus {
        crate::prolink::packets::CdjStatus {
            device_number: 1,
            play_state: crate::prolink::packets::PlayState::Playing,
            is_master: true,
            is_sync: false,
            is_on_air: true,
            is_playing_flag: true,
            pitch_raw: crate::prolink::PITCH_NORMAL,
            bpm_raw: 12800,
            track_bpm: Some(128.0),
            effective_bpm: 128.0,
            pitch_pct: 0.0,
            beat_count,
            beat_in_bar: 1,
            track_source_player: 1,
            track_slot: 3,
            track_type: 1,
            rekordbox_id,
            loop_ms: None,
        }
    }

    #[tokio::test]
    async fn master_phrase_kind_is_sent_as_cc_note_and_program() {
        use crate::state::{PhraseEntry, PhraseKind, SongStructure, TrackMood};

        let midi = Arc::new(MockMidiTransport::new());
        let midi_transport: Arc<dyn MidiTransport> = midi.clone();
        let cfg = new_shared(Config::default());
        cfg.write().midi.program.enabled = true;
        let state = new_shared_state(30);
        let phrase = |beat, kind| PhraseEntry {
            index: 1,
            beat,
            kind,
            has_fill: false,
            fill_beat: 0,
        };
        {
            let mut st = state.write();
            st.master.device_number = 1;
            st.apply_cdj_status(&cdj_at(7, 5));
            st.set_song_structure(
                1,
                7,
                SongStructure {
                    mood: TrackMood::Mid,
                    end_beat: 65,
                    phrases: vec![phrase(1, PhraseKind::Intro), phrase(33, PhraseKind::Verse1)],
                },
            );
            st.apply_cdj_status(&cdj_at(7, 5));
        }
        let (status_tx, status_rx) = broadcast::channel(8);
        let (_beat_tx, beat_rx) = broadcast::channel(8);
        let activity = Arc::new(Mutex::new(MidiActivity::default()));
        let handle = tokio::spawn(run_with_midi(
            midi_transport,
            state.clone(),
            beat_rx,
            status_rx,
            cfg,
            activity,
            None,
            None,
        ));
        let wake = || {
            let _ = status_tx.send(StatusEvent::Mixer(crate::prolink::packets::MixerStatus {
                device_number: 16,
                is_master: false,
                bpm_raw: 12800,
                track_bpm: Some(128.0),
                beat_in_bar: 1,
            }));
        };

        wake();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let msgs = midi.get_messages();
        assert!(msgs.contains(&cc(0, 20, 0).to_vec()));
        assert!(msgs.contains(&note_on(9, 40, 127).to_vec()));
        assert!(msgs.contains(&release(9, 40, true).to_vec()));
        assert!(msgs.contains(&program_change(0, 0).to_vec()));
        assert!(msgs.contains(&cc(0, 22, 28).to_vec())); // 33 - 5 beats left

        midi.clear_messages();
        state.write().apply_cdj_status(&cdj_at(7, 40));
        wake();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let msgs = midi.get_messages();
        assert!(msgs.contains(&cc(0, 20, 10).to_vec()));
        assert!(msgs.contains(&note_on(9, 41, 127).to_vec()));
        assert!(msgs.contains(&program_change(0, 1).to_vec()));
        assert!(msgs.contains(&cc(0, 22, 25).to_vec())); // 65 - 40 beats left

        handle.abort();
    }

    #[tokio::test]
    async fn master_phrase_fires_its_dmx_scene() {
        use crate::state::{PhraseEntry, PhraseKind, SongStructure, TrackMood};
        use autoblink_core_midi::scenes::{Decay, Event, Gate, Order, Row};

        let midi = Arc::new(MockMidiTransport::new());
        let cfg = new_shared(Config::default());
        {
            let mut c = cfg.write();
            c.scenes.enabled = true;
            c.scenes.channel = 3;
            c.scenes.rows = vec![Row {
                event: Event::Intro,
                tier: None,
                presets: vec![2],
                advance: 0,
                order: Order::Up,
                gate: Gate::Hold,
                decay: Decay::default(),
                holds: Vec::new(),
                add: false,
                none: false,
            }];
        }
        let state = new_shared_state(30);
        {
            let mut st = state.write();
            st.master.device_number = 1;
            st.apply_cdj_status(&cdj_at(7, 5));
            st.set_song_structure(
                1,
                7,
                SongStructure {
                    mood: TrackMood::Mid,
                    end_beat: 65,
                    phrases: vec![PhraseEntry {
                        index: 1,
                        beat: 1,
                        kind: PhraseKind::Intro,
                        has_fill: false,
                        fill_beat: 0,
                    }],
                },
            );
            st.apply_cdj_status(&cdj_at(7, 5));
        }
        let (status_tx, status_rx) = broadcast::channel(8);
        let (_beat_tx, beat_rx) = broadcast::channel(8);
        let handle = tokio::spawn(run_with_midi(
            midi.clone(),
            state,
            beat_rx,
            status_rx,
            cfg,
            Arc::new(Mutex::new(MidiActivity::default())),
            None,
            None,
        ));
        let _ = status_tx.send(StatusEvent::Mixer(crate::prolink::packets::MixerStatus {
            device_number: 16,
            is_master: false,
            bpm_raw: 12800,
            track_bpm: Some(128.0),
            beat_in_bar: 1,
        }));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let msgs = midi.get_messages();
        assert!(msgs.contains(&note_on(3, 2, 127).to_vec()));
        assert!(!msgs.contains(&note_on(3, 2, 0).to_vec()));
        handle.abort();
    }

    #[test]
    fn scene_input_guesses_only_without_phrases() {
        use crate::state::{PhraseEntry, PhraseKind, SongStructure, TrackMood, TrackOverview};

        let state = new_shared_state(30);
        {
            let mut st = state.write();
            st.master.device_number = 1;
            st.apply_cdj_status(&cdj_at(7, 5));
            st.master.bpm = 128.0;
            st.master.phrase_16_beat = 0;
            // A quiet first half and a loud second half, 1200 columns.
            let mut preview = vec![20u8; 600 * 6];
            preview.extend(vec![200u8; 600 * 6]);
            st.set_overview(
                1,
                TrackOverview {
                    rekordbox_id: 7,
                    preview,
                    ..Default::default()
                },
            );
            let d = st.devices.get_mut(&1).unwrap();
            d.playhead_ms = Some(150_000);
            d.track_length_ms = Some(200_000);
        }
        let input = scene_input(&state, (0, 0, None));
        assert_eq!(input.guess, Some(Event::Drop));
        assert_eq!(input.phrase16, 1);

        // Without a playhead, the guess has no position.
        state.write().devices.get_mut(&1).unwrap().playhead_ms = None;
        assert_eq!(scene_input(&state, (0, 0, None)).guess, None);
        state.write().devices.get_mut(&1).unwrap().playhead_ms = Some(150_000);

        // The phrases of the player replace the guess.
        state.write().set_song_structure(
            1,
            7,
            SongStructure {
                mood: TrackMood::Mid,
                end_beat: 65,
                phrases: vec![PhraseEntry {
                    index: 1,
                    beat: 1,
                    kind: PhraseKind::Intro,
                    has_fill: false,
                    fill_beat: 0,
                }],
            },
        );
        assert_eq!(scene_input(&state, (0, 0, None)).guess, None);
    }

    #[tokio::test]
    async fn a_scene_flash_sends_its_note_off_after_the_decay() {
        use autoblink_core_midi::scenes::{Decay, Event, Gate, Order, Row};

        let midi = Arc::new(MockMidiTransport::new());
        let cfg = new_shared(Config::default());
        {
            let mut c = cfg.write();
            c.scenes.enabled = true;
            c.scenes.rows = vec![Row {
                event: Event::Beat,
                tier: None,
                presets: vec![5],
                advance: 0,
                order: Order::Up,
                gate: Gate::Flash,
                decay: Decay::Ms(80),
                holds: Vec::new(),
                add: false,
                none: false,
            }];
        }
        let state = new_shared_state(30);
        state.write().master.source = Some(BeatSource::AbletonLink);
        let (_status_tx, status_rx) = broadcast::channel(8);
        let (beat_tx, beat_rx) = broadcast::channel(8);
        let handle = tokio::spawn(run_with_midi(
            midi.clone(),
            state,
            beat_rx,
            status_rx,
            cfg,
            Arc::new(Mutex::new(MidiActivity::default())),
            None,
            None,
        ));
        let _ = beat_tx.send(BeatEvent::LinkBeat {
            bpm: 120.0,
            beat_in_bar: 2,
            bar_phase: 0.25,
            beat_phase: 0.0,
            received_at: Instant::now(),
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let msgs = midi.get_messages();
        assert!(msgs.contains(&note_on(0, 5, 127).to_vec()));
        assert!(!msgs.contains(&note_on(0, 5, 0).to_vec()));
        // No other event wakes the task. The note off comes from the timer alone.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(midi.get_messages().contains(&note_on(0, 5, 0).to_vec()));
        handle.abort();
    }

    #[tokio::test]
    async fn scene_notes_and_fired_presets_go_to_the_dmx_engine() {
        use crate::dmx::DmxMsg;
        use autoblink_core_midi::scenes::{Decay, Event, Gate, Order, Row};

        let midi = Arc::new(MockMidiTransport::new());
        let cfg = new_shared(Config::default());
        {
            let mut c = cfg.write();
            c.scenes.enabled = true;
            c.scenes.rows = vec![Row {
                event: Event::Beat,
                tier: None,
                presets: vec![5],
                advance: 0,
                order: Order::Up,
                gate: Gate::Flash,
                decay: Decay::Ms(80),
                holds: Vec::new(),
                add: false,
                none: false,
            }];
        }
        let state = new_shared_state(30);
        state.write().master.source = Some(BeatSource::AbletonLink);
        let (_status_tx, status_rx) = broadcast::channel(8);
        let (beat_tx, beat_rx) = broadcast::channel(8);
        let (dmx_tx, mut dmx_rx) = tokio::sync::mpsc::channel(64);
        let handle = tokio::spawn(run_with_midi(
            midi.clone(),
            state,
            beat_rx,
            status_rx,
            cfg,
            Arc::new(Mutex::new(MidiActivity::default())),
            Some(dmx_tx),
            None,
        ));
        let _ = beat_tx.send(BeatEvent::LinkBeat {
            bpm: 120.0,
            beat_in_bar: 2,
            bar_phase: 0.25,
            beat_phase: 0.0,
            received_at: Instant::now(),
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mut got = Vec::new();
        while let Ok(m) = dmx_rx.try_recv() {
            got.push(m);
        }
        assert!(
            matches!(got.first(), Some(DmxMsg::Beat { beat_in_bar: 2, bpm, .. }) if *bpm == 120.0),
            "{got:?}"
        );
        assert!(got.contains(&DmxMsg::On(5)), "{got:?}");
        assert!(got.contains(&DmxMsg::Fired(Event::Beat, 5)), "{got:?}");
        assert!(got.contains(&DmxMsg::Off(5)), "{got:?}");
        handle.abort();
    }

    #[tokio::test]
    async fn autopilot_keeps_the_scene_notes_and_mutes_the_scene_dmx() {
        use crate::dmx::{AutoCtl, DmxMsg};
        use autoblink_core_dmx::Action;
        use autoblink_core_midi::scenes::{Decay, Event, Gate, Order, Row};

        let midi = Arc::new(MockMidiTransport::new());
        let cfg = new_shared(Config::default());
        {
            let mut c = cfg.write();
            c.scenes.enabled = true;
            c.scenes.rows = vec![Row {
                event: Event::Beat,
                tier: None,
                presets: vec![5],
                advance: 0,
                order: Order::Up,
                gate: Gate::Flash,
                decay: Decay::Ms(80),
                holds: Vec::new(),
                add: false,
                none: false,
            }];
        }
        let show = crate::dmx::SharedShow::default();
        show.write().auto.on = true;
        let ctl = Arc::new(AutoCtl::new(
            show,
            None,
            autoblink_core_dmx::Night::default().to_bytes(),
        ));
        let state = new_shared_state(30);
        state.write().master.source = Some(BeatSource::AbletonLink);
        let (_status_tx, status_rx) = broadcast::channel(8);
        let (beat_tx, beat_rx) = broadcast::channel(8);
        let (dmx_tx, mut dmx_rx) = tokio::sync::mpsc::channel(64);
        let handle = tokio::spawn(run_with_midi(
            midi.clone(),
            state,
            beat_rx,
            status_rx,
            cfg,
            Arc::new(Mutex::new(MidiActivity::default())),
            Some(dmx_tx),
            Some(Arc::clone(&ctl)),
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = beat_tx.send(BeatEvent::LinkBeat {
            bpm: 120.0,
            beat_in_bar: 2,
            bar_phase: 0.25,
            beat_phase: 0.0,
            received_at: Instant::now(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut got = Vec::new();
        while let Ok(m) = dmx_rx.try_recv() {
            got.push(m);
        }
        // The pilot turned on: it sends the picks and clears the scene layers of the box. The
        // scene engine sends its notes to the console, and no DMX message.
        assert!(
            got.iter()
                .any(|m| matches!(m, DmxMsg::Auto(Action::Energy { .. }))),
            "{got:?}"
        );
        assert!(
            got.iter().any(|m| matches!(m, DmxMsg::ClearScenes)),
            "{got:?}"
        );
        assert!(
            !got.iter()
                .any(|m| matches!(m, DmxMsg::On(_) | DmxMsg::Fired(..))),
            "{got:?}"
        );
        assert!(midi.get_messages().contains(&note_on(0, 5, 127).to_vec()));
        assert!(ctl.status.lock().is_some_and(|s| s.on));
        handle.abort();
    }

    #[test]
    fn test_scale01() {
        assert_eq!(scale01(0.0), 0);
        assert_eq!(scale01(0.5), 64);
        assert_eq!(scale01(1.0), 127);
        assert_eq!(scale01(-0.1), 0); // clamped
        assert_eq!(scale01(1.1), 127); // clamped
    }

    #[test]
    fn test_bpm_coarse() {
        assert_eq!(bpm_coarse(60.0), 0);
        assert_eq!(bpm_coarse(120.0), 60);
        assert_eq!(bpm_coarse(187.0), 127);
        assert_eq!(bpm_coarse(59.0), 0); // clamped
        assert_eq!(bpm_coarse(200.0), 127); // clamped
    }

    #[test]
    fn test_bpm_fine() {
        assert_eq!(bpm_fine(120.0), 0); // 120.00
        assert_eq!(bpm_fine(120.5), 64); // 120.50
        assert_eq!(bpm_fine(120.99), 126); // 120.99
        assert_eq!(bpm_fine(120.999), 127); // rounds to 127
    }

    #[test]
    fn test_pitch_cc() {
        assert_eq!(pitch_cc(-10.0), 0);
        assert_eq!(pitch_cc(0.0), 64);
        assert_eq!(pitch_cc(10.0), 127);
        assert_eq!(pitch_cc(-15.0), 0); // clamped
        assert_eq!(pitch_cc(15.0), 127); // clamped
        assert_eq!(pitch_cc(5.0), 95); // 0.75 * 127 = 95.25 rounded to 95
    }

    #[test]
    fn test_midi_message_helpers() {
        assert_eq!(note_on(0, 60, 127), [0x90, 60, 127]);
        assert_eq!(note_off(0, 60), [0x80, 60, 0]);
        assert_eq!(cc(2, 10, 99), [0xB2, 10, 99]);
        assert_eq!(note_on(17, 200, 200), [0x91, 72, 72]);
        assert_eq!(cc(31, 255, 255), [0xBF, 127, 127]);
    }

    #[test]
    fn beat_notes_follow_the_active_master_source() {
        assert!(prolink_beat_allowed(Some(BeatSource::ProLink), 1, 1));
        assert!(!prolink_beat_allowed(Some(BeatSource::ProLink), 1, 2));
        assert!(!prolink_beat_allowed(Some(BeatSource::AbletonLink), 0, 1));
        assert!(link_beat_allowed(Some(BeatSource::AbletonLink)));
        assert!(!link_beat_allowed(Some(BeatSource::ProLink)));
        assert!(!link_beat_allowed(None));
    }

    #[test]
    fn test_beat_velocity() {
        assert_eq!(beat_velocity(1), 127);
        assert_eq!(beat_velocity(2), 80);
        assert_eq!(beat_velocity(3), 64);
        assert_eq!(beat_velocity(4), 80);
    }

    #[test]
    fn test_fire_beat_notes_regular_and_downbeat() {
        let midi = MockMidiTransport::new();
        // The 0x80 note off: the setting "Note Off Velocity 0" is off.
        let note_cfg = NoteConfig {
            off_vel0: false,
            ..NoteConfig::default()
        };
        let activity = Arc::new(Mutex::new(MidiActivity::default()));

        fire_beat_notes(&midi, &note_cfg, 2, &activity);
        let msgs = midi.get_messages();
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[0],
            note_on(note_cfg.channel, note_cfg.beat, 80).to_vec()
        );
        assert_eq!(msgs[1], note_off(note_cfg.channel, note_cfg.beat).to_vec());

        midi.clear_messages();
        fire_beat_notes(&midi, &note_cfg, 1, &activity);
        let msgs = midi.get_messages();
        assert_eq!(msgs.len(), 4);
        assert_eq!(
            msgs[0],
            note_on(note_cfg.channel, note_cfg.beat, 127).to_vec()
        );
        assert_eq!(msgs[1], note_off(note_cfg.channel, note_cfg.beat).to_vec());
        assert_eq!(
            msgs[2],
            note_on(note_cfg.channel, note_cfg.downbeat, 127).to_vec()
        );
        assert_eq!(
            msgs[3],
            note_off(note_cfg.channel, note_cfg.downbeat).to_vec()
        );
    }

    #[tokio::test]
    async fn no_bass_note_pulses_on_cut_and_on_return() {
        let midi = Arc::new(MockMidiTransport::new());
        let midi_transport: Arc<dyn MidiTransport> = midi.clone();
        let state = new_shared_state(30);
        state.write().apply_cdj_status(&cdj_at(7, 5));
        let (status_tx, status_rx) = broadcast::channel(8);
        let (_beat_tx, beat_rx) = broadcast::channel(8);
        let activity = Arc::new(Mutex::new(MidiActivity::default()));
        let handle = tokio::spawn(run_with_midi(
            midi_transport,
            state.clone(),
            beat_rx,
            status_rx,
            new_shared(Config::default()),
            activity,
            None,
            None,
        ));
        let wake = || {
            let _ = status_tx.send(StatusEvent::Mixer(crate::prolink::packets::MixerStatus {
                device_number: 16,
                is_master: false,
                bpm_raw: 12800,
                track_bpm: Some(128.0),
                beat_in_bar: 1,
            }));
        };

        state.write().mixer[0].low = Some(0);
        wake();
        let pulse = vec![note_on(9, 39, 127).to_vec(), release(9, 39, true).to_vec()];
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi.get_messages().windows(2).any(|w| w == pulse));

        midi.clear_messages();
        state.write().mixer[0].low = Some(64);
        wake();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi.get_messages().windows(2).any(|w| w == pulse));

        handle.abort();
    }

    #[tokio::test]
    async fn runtime_note_config_changes_take_effect() {
        let midi = Arc::new(MockMidiTransport::new());
        let midi_transport: Arc<dyn MidiTransport> = midi.clone();
        let cfg = new_shared(Config::default());
        let state = new_shared_state(30);
        state.write().master.source = Some(BeatSource::AbletonLink);
        let (_status_tx, status_rx) = broadcast::channel(8);
        let (beat_tx, beat_rx) = broadcast::channel(8);
        let activity = Arc::new(Mutex::new(MidiActivity::default()));

        let handle = tokio::spawn(run_with_midi(
            midi_transport,
            state,
            beat_rx,
            status_rx,
            cfg.clone(),
            activity,
            None,
            None,
        ));

        let _ = beat_tx.send(BeatEvent::LinkBeat {
            bpm: 120.0,
            beat_in_bar: 2,
            bar_phase: 0.25,
            beat_phase: 0.5,
            received_at: Instant::now(),
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi.get_messages().contains(&note_on(9, 36, 80).to_vec()));

        midi.clear_messages();
        {
            let mut guard = cfg.write();
            guard.midi.notes.channel = 1;
            guard.midi.notes.beat = 40;
        }
        let _ = beat_tx.send(BeatEvent::LinkBeat {
            bpm: 120.0,
            beat_in_bar: 2,
            bar_phase: 0.25,
            beat_phase: 0.5,
            received_at: Instant::now(),
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi.get_messages().contains(&note_on(1, 40, 80).to_vec()));

        handle.abort();
    }

    #[tokio::test]
    async fn link_downbeat_is_sent_over_osc() {
        use crate::osc::{encode, Arg};

        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let cfg = new_shared(Config::default());
        {
            let mut c = cfg.write();
            c.osc.enabled = true;
            c.osc.targets = vec![rx.local_addr().unwrap().to_string()];
        }
        let state = new_shared_state(30);
        state.write().master.source = Some(BeatSource::AbletonLink);
        let (_status_tx, status_rx) = broadcast::channel(8);
        let (beat_tx, beat_rx) = broadcast::channel(8);
        let handle = tokio::spawn(run_with_midi(
            Arc::new(MockMidiTransport::new()),
            state,
            beat_rx,
            status_rx,
            cfg,
            Arc::new(Mutex::new(MidiActivity::default())),
            None,
            None,
        ));

        let _ = beat_tx.send(BeatEvent::LinkBeat {
            bpm: 120.0,
            beat_in_bar: 1,
            bar_phase: 0.0,
            beat_phase: 0.0,
            received_at: Instant::now(),
        });
        // Wait for the two messages, not for a fixed time. The start of the mapper can take
        // longer than 30 ms on a slow or busy computer.
        let want = [
            encode("/xdj/beat", &[Arg::I(1)]),
            encode("/xdj/downbeat", &[]),
        ];
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        rx.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !want.iter().all(|w| got.contains(w)) && Instant::now() < deadline {
            while let Ok(n) = rx.recv(&mut buf) {
                got.push(buf[..n].to_vec());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(got.contains(&want[0]));
        assert!(got.contains(&want[1]));

        handle.abort();
    }

    #[tokio::test]
    async fn runtime_cc_config_changes_take_effect() {
        let midi = Arc::new(MockMidiTransport::new());
        let midi_transport: Arc<dyn MidiTransport> = midi.clone();
        let cfg = new_shared(Config::default());
        let state = new_shared_state(30);
        state.write().master = MasterState {
            source: Some(BeatSource::ProLink),
            bpm: 128.0,
            pitch_pct: 0.0,
            bar_phase: 0.5,
            beat_phase: 0.25,
            is_playing: true,
            device_number: 1,
            ..Default::default()
        };
        let (status_tx, status_rx) = broadcast::channel(8);
        let (_beat_tx, beat_rx) = broadcast::channel(8);
        let activity = Arc::new(Mutex::new(MidiActivity::default()));

        let handle = tokio::spawn(run_with_midi(
            midi_transport,
            state.clone(),
            beat_rx,
            status_rx,
            cfg.clone(),
            activity,
            None,
            None,
        ));

        let _ = status_tx.send(StatusEvent::Mixer(crate::prolink::packets::MixerStatus {
            device_number: 16,
            is_master: true,
            bpm_raw: 12800,
            track_bpm: Some(128.0),
            beat_in_bar: 1,
        }));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi
            .get_messages()
            .contains(&cc(0, 2, pitch_cc(0.0)).to_vec()));

        midi.clear_messages();
        {
            let mut guard = cfg.write();
            guard.midi.cc.channel = 2;
            guard.midi.cc.pitch = 12;
        }
        state.write().master.pitch_pct = 5.0;
        let _ = status_tx.send(StatusEvent::Mixer(crate::prolink::packets::MixerStatus {
            device_number: 16,
            is_master: true,
            bpm_raw: 12800,
            track_bpm: Some(128.0),
            beat_in_bar: 1,
        }));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi
            .get_messages()
            .contains(&cc(2, 12, pitch_cc(5.0)).to_vec()));

        handle.abort();
    }

    #[tokio::test]
    async fn note_switches_stop_the_notes() {
        let midi = Arc::new(MockMidiTransport::new());
        let midi_transport: Arc<dyn MidiTransport> = midi.clone();
        let cfg = new_shared(Config::default());
        cfg.write().midi.notes.send.beat = false;
        let state = new_shared_state(30);
        state.write().master.source = Some(BeatSource::AbletonLink);
        let (_status_tx, status_rx) = broadcast::channel(8);
        let (beat_tx, beat_rx) = broadcast::channel(8);
        let activity = Arc::new(Mutex::new(MidiActivity::default()));
        let handle = tokio::spawn(run_with_midi(
            midi_transport,
            state,
            beat_rx,
            status_rx,
            cfg.clone(),
            activity,
            None,
            None,
        ));
        let downbeat = || {
            let _ = beat_tx.send(BeatEvent::LinkBeat {
                bpm: 120.0,
                beat_in_bar: 1,
                bar_phase: 0.0,
                beat_phase: 0.0,
                received_at: Instant::now(),
            });
        };

        downbeat();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let msgs = midi.get_messages();
        assert!(!msgs.contains(&note_on(9, 36, 127).to_vec()));
        assert!(msgs.contains(&note_on(9, 37, 127).to_vec()));

        midi.clear_messages();
        cfg.write().midi.notes.enabled = false;
        downbeat();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi.get_messages().iter().all(|m| m[0] & 0xF0 != 0x90));

        handle.abort();
    }

    #[tokio::test]
    async fn cc_switches_stop_the_ccs_and_resend_when_on() {
        let midi = Arc::new(MockMidiTransport::new());
        let midi_transport: Arc<dyn MidiTransport> = midi.clone();
        let cfg = new_shared(Config::default());
        cfg.write().midi.cc.send.pitch = false;
        let state = new_shared_state(30);
        state.write().master = MasterState {
            source: Some(BeatSource::ProLink),
            bpm: 128.0,
            is_playing: true,
            device_number: 1,
            ..Default::default()
        };
        let (status_tx, status_rx) = broadcast::channel(8);
        let (_beat_tx, beat_rx) = broadcast::channel(8);
        let activity = Arc::new(Mutex::new(MidiActivity::default()));
        let handle = tokio::spawn(run_with_midi(
            midi_transport,
            state.clone(),
            beat_rx,
            status_rx,
            cfg.clone(),
            activity,
            None,
            None,
        ));
        let wake = || {
            let _ = status_tx.send(StatusEvent::Mixer(crate::prolink::packets::MixerStatus {
                device_number: 16,
                is_master: true,
                bpm_raw: 12800,
                track_bpm: Some(128.0),
                beat_in_bar: 1,
            }));
        };
        let pitch_ccs = |msgs: Vec<Vec<u8>>| msgs.iter().filter(|m| m[..2] == [0xB0, 2]).count();

        wake();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let msgs = midi.get_messages();
        assert_eq!(pitch_ccs(msgs.clone()), 0);
        assert!(msgs.contains(&cc(0, 1, bpm_coarse(128.0)).to_vec()));

        // The pitch does not change. The CC goes out when its switch comes on.
        midi.clear_messages();
        cfg.write().midi.cc.send.pitch = true;
        wake();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi
            .get_messages()
            .contains(&cc(0, 2, pitch_cc(0.0)).to_vec()));

        midi.clear_messages();
        cfg.write().midi.cc.enabled = false;
        state.write().master.pitch_pct = 5.0;
        wake();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(midi.get_messages().iter().all(|m| m[0] & 0xF0 != 0xB0));

        handle.abort();
    }
}

// ── Beat note helper ──────────────────────────────────────────────────────────

/// Beat velocity by position: 127 on beat 1, 64 on beat 3, 80 on beats 2/4.
fn beat_velocity(beat_in_bar: u8) -> u8 {
    match beat_in_bar {
        1 => 127,
        3 => 64,
        _ => 80,
    }
}

/// Return true if a ProLink beat from `device` may fire beat notes.
/// The active master source must not be Ableton Link.
fn prolink_beat_allowed(master_source: Option<BeatSource>, master_num: u8, device: u8) -> bool {
    master_source != Some(BeatSource::AbletonLink) && (device == master_num || master_num == 0)
}

/// Return true if a Link beat may fire beat notes.
/// Link must be the active master source.
fn link_beat_allowed(master_source: Option<BeatSource>) -> bool {
    master_source == Some(BeatSource::AbletonLink)
}

/// Sends a note on and a note off when `on` is true.
fn pulse_note(
    midi: &dyn MidiTransport,
    ch: u8,
    note: u8,
    vel: u8,
    on: bool,
    activity: &Arc<Mutex<MidiActivity>>,
    vel0: bool,
) {
    if !on {
        return;
    }
    let _ = midi.send_message(&note_on(ch, note, vel));
    let _ = midi.send_message(&release(ch, note, vel0));
    // The UI counters are optional. Do not wait for the lock.
    if let Some(mut act) = activity.try_lock() {
        act.notes_sent += 1;
        remember(&mut act.recent_notes, (note, Instant::now()));
    }
}

/// Fire beat + downbeat notes through the MIDI connection.
fn fire_beat_notes(
    midi: &dyn MidiTransport,
    note_cfg: &NoteConfig,
    beat_in_bar: u8,
    activity: &Arc<Mutex<MidiActivity>>,
) {
    let n = note_cfg;
    let vel = beat_velocity(beat_in_bar);
    pulse_note(
        midi,
        n.channel,
        n.beat,
        vel,
        n.enabled && n.send.beat,
        activity,
        n.off_vel0,
    );
    if beat_in_bar == 1 {
        let on = n.enabled && n.send.downbeat;
        pulse_note(midi, n.channel, n.downbeat, 127, on, activity, n.off_vel0);
    }
}

/// Send `/beat` on every beat, and `/downbeat` on beat 1.
fn send_osc_beat(osc: &OscOut, cfg: &SharedConfig, beat_in_bar: u8) {
    osc.send(cfg, "/beat", &[Arg::I(beat_in_bar.into())]);
    if beat_in_bar == 1 {
        osc.send(cfg, "/downbeat", &[]);
    }
}

/// Sends one message of the DMX scenes.
fn send_scene(midi: &dyn MidiTransport, o: Out, activity: &Arc<Mutex<MidiActivity>>, vel0: bool) {
    match o {
        Out::Note { ch, note, vel } => pulse_note(midi, ch, note, vel, true, activity, vel0),
        Out::NoteOn { ch, note, vel } => {
            let _ = midi.send_message(&note_on(ch, note, vel));
            // The UI counters are optional. Do not wait for the lock.
            if let Some(mut act) = activity.try_lock() {
                act.notes_sent += 1;
                remember(&mut act.recent_notes, (note, Instant::now()));
            }
        }
        Out::NoteOff { ch, note } => {
            let _ = midi.send_message(&release(ch, note, vel0));
        }
        _ => {}
    }
}

/// Sends a message to the DMX engine. A full channel drops the message, so that the mapper does
/// not wait.
fn dmx_send(dmx: Option<&DmxTx>, msg: DmxMsg) {
    if let Some(tx) = dmx {
        let _ = tx.try_send(msg);
    }
}

/// Sends the note of a preset to the DMX engine, as the firmware does. The other messages and the
/// extra notes go only to MIDI.
fn scene_to_dmx(dmx: Option<&DmxTx>, c: &ScenesConfig, o: Out) {
    let preset = |ch: u8, note: u8| {
        note.checked_sub(c.first_note)
            .filter(|p| ch == c.channel && *p < c.count)
    };
    let msg = match o {
        Out::NoteOn { ch, note, .. } => preset(ch, note).map(DmxMsg::On),
        Out::NoteOff { ch, note } | Out::Release { ch, note } => preset(ch, note).map(DmxMsg::Off),
        _ => None,
    };
    if let Some(m) = msg {
        dmx_send(dmx, m);
    }
}

/// Sends the presets that the scenes fired to the DMX engine.
fn fired_to_dmx(scenes: &mut Scenes, dmx: Option<&DmxTx>) {
    scenes.drain_fired(|e, p| dmx_send(dmx, DmxMsg::Fired(e, p)));
}

/// Returns the state of the master deck for the DMX scenes. `prev_guess` is the master deck, the
/// track and the guess of the previous call. A new master deck or a new track starts without a
/// previous guess.
fn scene_input(state: &SharedState, prev_guess: (u8, u32, Option<Event>)) -> SceneInput {
    let st = state.read();
    let dev = st.devices.get(&st.master.device_number);
    let prev_guess = (prev_guess.0 == st.master.device_number
        && Some(prev_guess.1) == dev.map(|d| d.rekordbox_id))
    .then_some(prev_guess.2)
    .flatten();
    // The guess is only for a track without phrases.
    let guess = dev
        .filter(|d| {
            d.song_structure
                .as_ref()
                .is_none_or(|ss| ss.phrases.is_empty())
        })
        .and_then(|d| {
            d.guess.as_ref()?.bucket_ahead(
                d.playhead_ms?,
                d.track_length_ms?,
                st.master.bpm,
                prev_guess,
            )
        });
    let phrase = st.master_phrase().zip(dev).map(|(info, d)| {
        let entry = d
            .song_structure
            .as_ref()
            .and_then(|ss| ss.phrases.get(info.idx));
        ScenePhrase {
            idx: info.idx,
            code: info.kind.code(),
            beats_left: info.beats_left,
            fill_beats_left: entry
                .filter(|e| e.has_fill)
                .map(|e| u32::from(e.fill_beat).saturating_sub(d.beat_count)),
        }
    });
    SceneInput {
        device: st.master.device_number,
        track: dev.map_or(0, |d| d.rekordbox_id),
        playing: st.master.is_playing,
        bpm: st.master.bpm,
        phrase,
        bass_cut: Some(st.no_bass()),
        guess,
        // DjState stores 0..=15. The web status uses the same rule.
        phrase16: if st.master.bpm > 0.0 {
            st.master.phrase_16_beat.min(15) + 1
        } else {
            0
        },
        // The DMX scenes loop sets the tier of the autopilot.
        tier: None,
    }
}

// ── Previous CC values (to suppress duplicate sends) ─────────────────────────

#[derive(Default)]
struct PrevCc {
    bpm_coarse: u8,
    bpm_fine: u8,
    pitch: u8,
    bar_phase: u8,
    beat_phase: u8,
    playing: u8,
    master_deck: u8,
    phrase_16: u8,
    phrase_progress: u8,
    phrase_beats_left: u8,
}

// ── Main mapper task ──────────────────────────────────────────────────────────

// ponytail: 8 arguments. A struct of the DMX handles replaces `dmx` and `auto` when one more is due.
#[allow(clippy::too_many_arguments)]
async fn run_with_midi(
    midi: Arc<dyn MidiTransport>,
    state: SharedState,
    mut beat_rx: broadcast::Receiver<BeatEvent>,
    mut status_rx: broadcast::Receiver<StatusEvent>,
    cfg: SharedConfig,
    activity: Arc<Mutex<MidiActivity>>,
    dmx: Option<DmxTx>,
    auto: Option<Arc<AutoCtl>>,
) {
    let dmx = dmx.as_ref();
    let mut prev = PrevCc::default();
    let mut prev_phrase_idx: Option<usize> = None;
    // (device, rekordbox_id, phrase index) of the last phrase kind that was sent.
    let mut prev_phrase_key: Option<(u8, u32, usize)> = None;
    let mut prev_phrase_16_beat: u8 = 0;
    let mut prev_no_bass = false;
    let osc = OscOut::with_activity(Arc::clone(&activity));
    let mut prev_osc_bpm = 0.0f32;
    // The OSC values have their own previous values: a CC switch must not change the OSC output.
    let mut prev_osc_playing = 0u8;
    let mut prev_osc_master = 0u8;
    let mut prev_osc_progress = 0u8;
    let mut prev_osc_beats_left = u32::MAX;
    // (device, rekordbox_id, title) of the last track that was sent over OSC.
    let mut prev_osc_track: Option<(u8, u32, String)> = None;
    let mut scenes = Scenes::default();
    // The master deck and the last guess of `scene_input`. The guess keeps a Drop or a Break near
    // its threshold.
    let mut prev_guess: (u8, u32, Option<Event>) = (0, 0, None);
    // The DMX engine uses the same epoch. Thus the times of the autopilot actions match.
    let start = crate::runtime::epoch();
    let now_ms = || start.elapsed().as_millis() as u64;
    // The pilot ticks at each pass, also when the MIDI sources are quiet.
    let mut pilot = auto.map(|ctl| HostPilot::new(ctl, now_ms()));
    let mut pilot_tick = tokio::time::interval(Duration::from_millis(250));
    pilot_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tracing::info!("MIDI mapper task started");

    loop {
        // Wake up for the note off of a scene flash.
        let flash_off = scenes
            .next_off_ms()
            .map(|ms| tokio::time::Instant::from_std(start + Duration::from_millis(ms)));
        tokio::select! {
            _ = async { tokio::time::sleep_until(flash_off.unwrap()).await }, if flash_off.is_some() => {}
            _ = pilot_tick.tick(), if pilot.is_some() => {}

            evt = beat_rx.recv() => {
                match evt {
                    Ok(BeatEvent::Beat { packet: bp, received_at }) => {
                        // Only trigger notes / CCs for the master deck of the active source.
                        let (master_num, master_source) = {
                            let st = state.read();
                            (st.master.device_number, st.master.source)
                        };
                        if !prolink_beat_allowed(master_source, master_num, bp.device_number) {
                            continue;
                        }

                        let note_cfg = cfg.read().midi.notes;
                        fire_beat_notes(midi.as_ref(), &note_cfg, bp.beat_in_bar, &activity);
                        let (scene_cfg, vel0) = {
                            let c = cfg.read();
                            (c.scenes.clone(), c.midi.notes.off_vel0)
                        };
                        dmx_send(dmx, DmxMsg::Beat {
                            beat_in_bar: bp.beat_in_bar,
                            bpm: bp.effective_bpm,
                            at: received_at,
                        });
                        // While the autopilot drives, the scene engine sends its notes and no DMX
                        // message.
                        let quiet = pilot.as_ref().is_some_and(HostPilot::on);
                        scenes.beat(&scene_cfg, now_ms(), bp.beat_in_bar, &mut |o| {
                            send_scene(midi.as_ref(), o, &activity, vel0);
                            if !quiet {
                                scene_to_dmx(dmx, &scene_cfg, o);
                            }
                        });
                        fired_to_dmx(&mut scenes, dmx.filter(|_| !quiet));
                        send_osc_beat(&osc, &cfg, bp.beat_in_bar);
                        tracing::debug!(
                            device = bp.device_number,
                            beat = bp.beat_in_bar,
                            bpm = %format!("{:.2}", bp.effective_bpm),
                            "Beat"
                        );
                    }
                    Ok(BeatEvent::AbsPosition { .. }) => {
                        // Phase updates handled via shared state CCs below.
                    }
                    Ok(BeatEvent::LinkBeat { bpm, beat_in_bar, received_at, .. }) => {
                        if !link_beat_allowed(state.read().master.source) {
                            continue;
                        }
                        let note_cfg = cfg.read().midi.notes;
                        fire_beat_notes(midi.as_ref(), &note_cfg, beat_in_bar, &activity);
                        let (scene_cfg, vel0) = {
                            let c = cfg.read();
                            (c.scenes.clone(), c.midi.notes.off_vel0)
                        };
                        dmx_send(dmx, DmxMsg::Beat { beat_in_bar, bpm, at: received_at });
                        let quiet = pilot.as_ref().is_some_and(HostPilot::on);
                        scenes.beat(&scene_cfg, now_ms(), beat_in_bar, &mut |o| {
                            send_scene(midi.as_ref(), o, &activity, vel0);
                            if !quiet {
                                scene_to_dmx(dmx, &scene_cfg, o);
                            }
                        });
                        fired_to_dmx(&mut scenes, dmx.filter(|_| !quiet));
                        send_osc_beat(&osc, &cfg, beat_in_bar);
                        tracing::debug!(
                            beat = beat_in_bar,
                            bpm = %format!("{:.2}", bpm),
                            "Link beat"
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                }
            }

            evt = status_rx.recv() => {
                match evt {
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                }
            }
        }

        // ── CC updates ────────────────────────────────────────────────────────
        let master = state.read().master.clone();
        let cc_cfg: CcConfig = cfg.read().midi.cc;

        let new_bpm_coarse = bpm_coarse(master.bpm);
        let new_bpm_fine = bpm_fine(master.bpm);
        let new_pitch = pitch_cc(master.pitch_pct);
        let new_bar_phase = scale01(master.bar_phase);
        let new_beat_phase = scale01(master.beat_phase);
        let new_playing: u8 = if master.is_playing { 127 } else { 0 };
        let new_master_deck = master.device_number.min(127);

        // ── OSC state updates ─────────────────────────────────────────────────
        let osc_bpm = (master.bpm * 100.0).round() as f32 / 100.0;
        if osc_bpm != prev_osc_bpm {
            prev_osc_bpm = osc_bpm;
            osc.send(&cfg, "/bpm", &[Arg::F(osc_bpm)]);
        }
        if new_playing != prev_osc_playing {
            prev_osc_playing = new_playing;
            osc.send(&cfg, "/playing", &[Arg::I((new_playing > 0).into())]);
        }
        if new_master_deck != prev_osc_master {
            prev_osc_master = new_master_deck;
            osc.send(&cfg, "/master", &[Arg::I(new_master_deck.into())]);
        }
        let track = {
            let st = state.read();
            st.devices
                .get(&master.device_number)
                .filter(|d| d.rekordbox_id != 0)
                .map(|d| {
                    (
                        d.rekordbox_id,
                        d.track_title.clone(),
                        d.track_artist.clone(),
                    )
                })
        };
        if let Some((id, title, artist)) = track {
            let key = (master.device_number, id, title.clone());
            if prev_osc_track.as_ref() != Some(&key) {
                prev_osc_track = Some(key);
                osc.send(
                    &cfg,
                    "/track",
                    &[Arg::S(&title), Arg::S(&artist), Arg::I(id as i32)],
                );
            }
        }

        // A CC that is off forgets its previous value, so the CC is sent again when it comes on.
        macro_rules! send_cc_if_changed {
            ($prev:expr, $new:expr, $num:expr, $ch:expr, $on:expr) => {
                if !(cc_cfg.enabled && $on) {
                    $prev = u8::MAX;
                } else if $prev != $new {
                    $prev = $new;
                    let _ = midi.send_message(&cc($ch, $num, $new));
                    // The UI counters are optional. Do not wait for the lock.
                    if let Some(mut act) = activity.try_lock() {
                        act.cc_sent += 1;
                        remember(&mut act.recent_ccs, ($num, $new, Instant::now()));
                    }
                }
            };
        }

        send_cc_if_changed!(
            prev.bpm_coarse,
            new_bpm_coarse,
            cc_cfg.bpm_coarse,
            cc_cfg.channel,
            cc_cfg.send.bpm_coarse
        );
        send_cc_if_changed!(
            prev.bpm_fine,
            new_bpm_fine,
            cc_cfg.bpm_fine,
            cc_cfg.channel,
            cc_cfg.send.bpm_fine
        );
        send_cc_if_changed!(
            prev.pitch,
            new_pitch,
            cc_cfg.pitch,
            cc_cfg.channel,
            cc_cfg.send.pitch
        );
        send_cc_if_changed!(
            prev.bar_phase,
            new_bar_phase,
            cc_cfg.bar_phase,
            cc_cfg.channel,
            cc_cfg.send.bar_phase
        );
        send_cc_if_changed!(
            prev.beat_phase,
            new_beat_phase,
            cc_cfg.beat_phase,
            cc_cfg.channel,
            cc_cfg.send.beat_phase
        );
        send_cc_if_changed!(
            prev.playing,
            new_playing,
            cc_cfg.playing,
            cc_cfg.channel,
            cc_cfg.send.playing
        );
        send_cc_if_changed!(
            prev.master_deck,
            new_master_deck,
            cc_cfg.master_deck,
            cc_cfg.channel,
            cc_cfg.send.master_deck
        );

        let phrase_16_on = cc_cfg.enabled && cc_cfg.send.phrase_16;
        if phrase_16_on && master.phrase_16_beat == 0 && prev_phrase_16_beat != 0 {
            let new_phrase_16 = 0u8;
            if prev.phrase_16 != new_phrase_16 {
                prev.phrase_16 = new_phrase_16;
                let _ = midi.send_message(&cc(cc_cfg.channel, cc_cfg.phrase_16, new_phrase_16));
                // The UI counters are optional. Do not wait for the lock.
                if let Some(mut act) = activity.try_lock() {
                    act.cc_sent += 1;
                    remember(
                        &mut act.recent_ccs,
                        (cc_cfg.phrase_16, new_phrase_16, Instant::now()),
                    );
                }
            }
        }
        prev_phrase_16_beat = master.phrase_16_beat;

        // ── Phrase change detection ───────────────────────────────────────────
        // Check if the master deck's phrase changed; fire a MIDI note if so.
        if master.device_number > 0 {
            let cur_phrase = state
                .read()
                .devices
                .get(&master.device_number)
                .and_then(|d| d.current_phrase_idx);

            if cur_phrase != prev_phrase_idx && cur_phrase.is_some() && prev_phrase_idx.is_some() {
                let n = cfg.read().midi.notes;
                let on = n.enabled && n.send.phrase_change;
                pulse_note(
                    midi.as_ref(),
                    n.channel,
                    n.phrase_change,
                    127,
                    on,
                    &activity,
                    n.off_vel0,
                );
                tracing::debug!(note = n.phrase_change, on, "Phrase change");
            }
            prev_phrase_idx = cur_phrase;
        }

        // ── Phrase kind output ────────────────────────────────────────────────
        // Send the kind of the master phrase as a CC, a note and an optional Program Change.
        // This also fires on a track load and on a master switch, not only at a phrase boundary.
        // When the master role goes away and comes back, the same phrase fires again.
        let (phrase, rekordbox_id) = {
            let st = state.read();
            let id = st
                .devices
                .get(&master.device_number)
                .map_or(0, |d| d.rekordbox_id);
            (st.master_phrase(), id)
        };
        if let Some(info) = phrase {
            let key = (master.device_number, rekordbox_id, info.idx);
            if prev_phrase_key != Some(key) {
                prev_phrase_key = Some(key);
                if let Some(code) = info.kind.code() {
                    let cfg_now = cfg.read().midi.clone();
                    let kind_val = code * 10;
                    let c = cfg_now.cc;
                    if c.enabled && c.send.phrase_kind {
                        let _ = midi.send_message(&cc(c.channel, c.phrase_kind, kind_val));
                        // The UI counters are optional. Do not wait for the lock.
                        if let Some(mut act) = activity.try_lock() {
                            act.cc_sent += 1;
                            remember(
                                &mut act.recent_ccs,
                                (c.phrase_kind, kind_val, Instant::now()),
                            );
                        }
                    }
                    let n = cfg_now.notes;
                    let note = n.phrase_base.saturating_add(code);
                    let on = n.enabled && n.send.phrase_kind;
                    pulse_note(
                        midi.as_ref(),
                        n.channel,
                        note,
                        127,
                        on,
                        &activity,
                        n.off_vel0,
                    );
                    if cfg_now.program.enabled {
                        let _ = midi.send_message(&program_change(cfg_now.program.channel, code));
                    }
                    osc.send(
                        &cfg,
                        "/phrase",
                        &[Arg::S(&info.kind.to_string()), Arg::I(code.into())],
                    );
                    tracing::debug!(kind = %info.kind, code, "Phrase kind MIDI sent");
                }
            }
            if scale01(info.progress) != prev_osc_progress {
                prev_osc_progress = scale01(info.progress);
                osc.send(&cfg, "/phrase/progress", &[Arg::F(info.progress as f32)]);
            }
            if info.beats_left != prev_osc_beats_left {
                prev_osc_beats_left = info.beats_left;
                osc.send(
                    &cfg,
                    "/phrase/beats_left",
                    &[Arg::I(info.beats_left as i32)],
                );
            }
            send_cc_if_changed!(
                prev.phrase_progress,
                scale01(info.progress),
                cc_cfg.phrase_progress,
                cc_cfg.channel,
                cc_cfg.send.phrase_progress
            );
            send_cc_if_changed!(
                prev.phrase_beats_left,
                info.beats_left.min(127) as u8,
                cc_cfg.phrase_beats_left,
                cc_cfg.channel,
                cc_cfg.send.phrase_beats_left
            );
        } else {
            prev_phrase_key = None;
        }

        // ── NO_BASS trigger ───────────────────────────────────────────────────
        // The note pulses when the bass is cut on all live mixer channels.
        // The note pulses again when the bass comes back.
        let no_bass = state.read().no_bass();
        if no_bass != prev_no_bass {
            prev_no_bass = no_bass;
            let n = cfg.read().midi.notes;
            let on = n.enabled && n.send.no_bass;
            pulse_note(
                midi.as_ref(),
                n.channel,
                n.no_bass,
                127,
                on,
                &activity,
                n.off_vel0,
            );
            osc.send(&cfg, "/no_bass", &[Arg::I(no_bass.into())]);
            tracing::debug!(no_bass, note = n.no_bass, on, "NO_BASS");
        }

        // ── DMX scenes ────────────────────────────────────────────────────────
        let (scene_cfg, vel0) = {
            let c = cfg.read();
            (c.scenes.clone(), c.midi.notes.off_vel0)
        };
        let mut input = scene_input(&state, prev_guess);
        prev_guess = (input.device, input.track, input.guess);
        let take_over = pilot.as_mut().is_some_and(HostPilot::refresh);
        let quiet = pilot.as_ref().is_some_and(HostPilot::on);
        let t = now_ms();
        let facts = autopilot::facts(&state, t);
        input.tier = pilot.as_ref().and_then(|p| p.tier_now(&facts));
        // When the autopilot turns on, the box looks of the scenes end. The notes on the console
        // stay, because the scene engine keeps its notes while the autopilot drives.
        if take_over {
            dmx_send(dmx, DmxMsg::ClearScenes);
        }
        scenes.update(&scene_cfg, t, &input, &mut |o| {
            send_scene(midi.as_ref(), o, &activity, vel0);
            if !quiet {
                scene_to_dmx(dmx, &scene_cfg, o);
            }
        });
        fired_to_dmx(&mut scenes, dmx.filter(|_| !quiet));
        let scene = scenes.status(&scene_cfg);
        if let Some(p) = pilot.as_mut() {
            p.tick(t, facts, &scene.events, dmx);
        }
        // The UI counters are optional. Do not wait for the lock.
        if let Some(mut act) = activity.try_lock() {
            act.scene = scene;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    midi: Arc<dyn MidiTransport>,
    state: SharedState,
    beat_rx: broadcast::Receiver<BeatEvent>,
    status_rx: broadcast::Receiver<StatusEvent>,
    cfg: SharedConfig,
    activity: Arc<Mutex<MidiActivity>>,
    dmx: Option<DmxTx>,
    auto: Option<Arc<AutoCtl>>,
) {
    run_with_midi(midi, state, beat_rx, status_rx, cfg, activity, dmx, auto).await;
}
