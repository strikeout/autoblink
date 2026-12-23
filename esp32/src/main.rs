//! AUTOBLINK firmware for the WT32-ETH01 (ESP32 + LAN8720 Ethernet).
//!
//! The firmware joins the Pro DJ Link network on the Ethernet port as a virtual CDJ. It reads
//! the beats, the player status and the track data from the players. The MIDI output on IO17
//! sends the clock, the notes and the CCs. IO32 shows the beats. IO33 shows the beats and the
//! state of the box (see `led.rs`). The firmware serves the web
//! page on its own WiFi network at http://192.168.1.1. When the settings have a join network,
//! the page is also on that network, at the address from its DHCP server and at
//! http://autoblink.local.

#[cfg(feature = "dmx")]
mod artnet;
#[cfg(feature = "dmx")]
mod dmx;
mod led;
mod logring;
mod mem;
mod mic;
mod midi;
mod net;
#[cfg_attr(not(feature = "dmx"), allow(dead_code))]
mod ofl;
mod ota;
mod prolink;
#[cfg(feature = "dmx")]
mod sacn;
mod settings;
#[cfg(feature = "dmx")]
mod show;
mod tracks;
mod ui;
mod webui;

use std::ffi::CStr;
use std::net::Ipv4Addr;
#[cfg(feature = "dmx")]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use autoblink_core_prolink::Tracker;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::gpio::PinDriver;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::task::queue::Queue;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::mdns::EspMdns;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys;

use crate::midi::MidiStatus;
use crate::net::{EthPins, AP_IP};
use crate::ota::OtaStatus;
use crate::prolink::LinkInfo;
use crate::settings::Settings;
use crate::tracks::Tracks;

/// The state that the receive threads write and the web page reads.
pub struct State {
    pub tracker: Mutex<Tracker>,
    /// The Ethernet address, for the "iface" field of the status.
    pub iface: Mutex<String>,
    pub midi: Mutex<MidiStatus>,
    pub tracks: Tracks,
    /// The interface of Pro DJ Link: the Ethernet port, or the joined WiFi network when the port
    /// has no address or has no player. `None` while the two interfaces have no address.
    pub link: Mutex<Option<LinkInfo>>,
    /// The device number of the virtual CDJ. 0 while it is not on the network.
    pub own_device: AtomicU8,
    /// `true` while the settings have a join network and the firmware is not connected to it.
    pub wifi_join_down: AtomicBool,
    /// The reason for the last restart, for example "power-on" or "panic".
    pub reset_reason: &'static str,
    /// The state of the firmware update for the page.
    pub ota: Mutex<OtaStatus>,
    /// A preset that the page asked to test. The MIDI thread sends its note. `u8::MAX` is none.
    pub scene_test: AtomicU8,
    /// The live controls of the DMX output.
    #[cfg(feature = "dmx")]
    pub dmx_live: dmx::DmxLive,
    /// The DMX part of the status. The `dmx` thread writes it.
    #[cfg(feature = "dmx")]
    pub dmx_status: Mutex<dmx::DmxStatus>,
    /// The DMX show. The `dmx` thread reads it for each frame.
    #[cfg(feature = "dmx")]
    pub show: Arc<Mutex<autoblink_core_dmx::Show>>,
    /// The flash partition of the show. `None` when the partition table has no show partition.
    #[cfg(feature = "dmx")]
    pub show_store: Mutex<Option<show::ShowStore>>,
    /// The Art-Net socket. `main` sets it after the network starts, and the `dmx` thread reads
    /// it. The OTA maintenance start does not set it.
    #[cfg(feature = "dmx")]
    pub artnet: std::sync::OnceLock<std::net::UdpSocket>,
    /// The sACN socket. `main` sets it with the Art-Net socket.
    #[cfg(feature = "dmx")]
    pub sacn: std::sync::OnceLock<std::net::UdpSocket>,
    /// The tier that the page pins for the autopilot: 0 is Auto, 1 is Calm, 2 is Groove and 3
    /// is Peak. `AUTO_PIN_NONE` is no request. The `midi` thread takes the value.
    #[cfg(feature = "dmx")]
    pub auto_pin: AtomicU8,
    /// The autopilot part of the status. The `midi` thread writes it.
    #[cfg(feature = "dmx")]
    pub auto_status: Mutex<Option<dmx::AutoStatus>>,
    /// The number of saved shows since the start. `POST /show` increments it after it replaces
    /// the show. The `midi` thread then copies the autopilot settings again.
    #[cfg(feature = "dmx")]
    pub show_rev: AtomicU32,
    /// True when the box changed the show in RAM. The main loop then writes it to the flash.
    #[cfg(feature = "dmx")]
    pub show_dirty: AtomicBool,
    /// The night memory of the autopilot. The `midi` thread puts the bytes, and the main loop
    /// writes them to NVS.
    #[cfg(feature = "dmx")]
    pub night: Mutex<Option<[u8; autoblink_core_dmx::NIGHT_BYTES]>>,
    /// The mic beat. The `mic` thread writes it.
    pub mic: Mutex<mic::MicView>,
    /// True while the mic is the master. The `mic` thread writes it.
    pub mic_master: AtomicBool,
    /// The offset of the mic for NVS, in µs. The `mic` thread puts it, and the main loop writes
    /// it.
    pub mic_offset: Mutex<Option<i32>>,
    /// The Ethernet port, the joined WiFi network and the own WiFi network, in this order. The
    /// `dmx` thread replies to an ArtPoll on the interface in the subnet of the desk.
    #[cfg(feature = "dmx")]
    pub artnet_ifaces: Mutex<[Option<artnet::Iface>; 3]>,
    start: Instant,
}

/// The receivers of a master beat: the beat LED, the `dmx` thread, the `midi` thread and the
/// page. The Pro DJ Link receive thread and the `mic` thread send to them.
#[derive(Clone)]
pub struct BeatOut {
    #[cfg(feature = "dmx")]
    dmx: Arc<Queue<dmx::DmxMsg>>,
    midi: Arc<Queue<midi::Beat>>,
    page: Arc<Queue<(u8, u8)>>,
}

impl BeatOut {
    /// Sends `beat` to each receiver. A full queue drops the beat, so the sender never waits.
    pub fn send(&self, beat: midi::Beat) {
        led::beat(beat.beat_in_bar, beat.at_us / 1000);
        #[cfg(feature = "dmx")]
        let _ = self.dmx.send_back(
            dmx::DmxMsg::Beat {
                beat_in_bar: beat.beat_in_bar,
                bpm: beat.bpm,
                at_ms: beat.at_us / 1000,
            },
            0,
        );
        let _ = self.midi.send_back(beat, 0);
        let _ = self.page.send_back((beat.device, beat.beat_in_bar), 0);
    }
}

/// The value of `State::auto_pin` when the page asks for no change.
#[cfg(feature = "dmx")]
pub const AUTO_PIN_NONE: u8 = u8::MAX;

impl State {
    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    pub fn now_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
}

fn main() {
    sys::link_patches();
    logring::init();
    if let Err(e) = run() {
        // A start failure can be temporary, for example an Ethernet or NVS error. A restart
        // tries again. Without it, the box stays dead until a power cycle.
        log::error!("The firmware restarts: {e:#}");
        thread::sleep(Duration::from_secs(1));
        // SAFETY: esp_restart has no preconditions.
        unsafe { sys::esp_restart() };
    }
}

fn run() -> anyhow::Result<()> {
    // SAFETY: esp_reset_reason has no preconditions.
    let reset_reason = reset_reason(unsafe { sys::esp_reset_reason() });
    log::info!(
        "AUTOBLINK {} starts. Reason for the restart: {reset_reason}",
        env!("CARGO_PKG_VERSION")
    );
    logring::report_core_dump();
    let p = Peripherals::take()?;
    let sysloop = EspSystemEventLoop::take()?;
    let nvs = EspDefaultNvsPartition::take()?;
    let (install, ota_error) = ota::take_request(&nvs)?;
    // IO33 stays on until the LED timer starts. Then it shows the state of the box.
    let mut status_led = PinDriver::output(p.pins.gpio33)?;
    status_led.set_high()?;

    let mut mac = [0u8; 6];
    // SAFETY: the buffer has the 6 bytes that a MAC address needs.
    sys::esp!(unsafe {
        sys::esp_read_mac(mac.as_mut_ptr(), sys::esp_mac_type_t_ESP_MAC_WIFI_SOFTAP)
    })?;
    let default_ssid = format!("autoblink-{:02X}{:02X}", mac[4], mac[5]);
    let settings = Settings::new(nvs, default_ssid)?;

    // The state needs nothing from the network. Thus the DMX output can start before the network.
    #[cfg(feature = "dmx")]
    let mut show_store = show::ShowStore::open();
    #[cfg(feature = "dmx")]
    let show = Arc::new(Mutex::new(
        show_store.as_mut().map(|s| s.load()).unwrap_or_default(),
    ));
    let state = Arc::new(State {
        tracker: Mutex::new(Tracker::new()),
        iface: Mutex::new("Ethernet: no address".into()),
        midi: Mutex::new(MidiStatus::default()),
        tracks: Tracks::default(),
        link: Mutex::new(None),
        own_device: AtomicU8::new(0),
        wifi_join_down: AtomicBool::new(false),
        reset_reason,
        ota: Mutex::new(OtaStatus {
            state: if ota_error.is_some() { "error" } else { "" },
            error: ota_error,
            ..Default::default()
        }),
        scene_test: AtomicU8::new(u8::MAX),
        #[cfg(feature = "dmx")]
        dmx_live: dmx::DmxLive::default(),
        #[cfg(feature = "dmx")]
        dmx_status: Mutex::new(dmx::DmxStatus::default()),
        #[cfg(feature = "dmx")]
        show: show.clone(),
        #[cfg(feature = "dmx")]
        show_store: Mutex::new(show_store),
        #[cfg(feature = "dmx")]
        artnet: std::sync::OnceLock::new(),
        #[cfg(feature = "dmx")]
        sacn: std::sync::OnceLock::new(),
        #[cfg(feature = "dmx")]
        auto_pin: AtomicU8::new(AUTO_PIN_NONE),
        #[cfg(feature = "dmx")]
        auto_status: Mutex::new(None),
        #[cfg(feature = "dmx")]
        show_rev: AtomicU32::new(0),
        #[cfg(feature = "dmx")]
        show_dirty: AtomicBool::new(false),
        #[cfg(feature = "dmx")]
        night: Mutex::new(None),
        mic: Mutex::new(mic::MicView::default()),
        mic_master: AtomicBool::new(false),
        mic_offset: Mutex::new(None),
        #[cfg(feature = "dmx")]
        artnet_ifaces: Mutex::new([None; 3]),
        start: Instant::now(),
    });
    // The maintenance start of a firmware update also sends the idle look.
    #[cfg(feature = "dmx")]
    let dmx_q = dmx::start(
        p.uart1,
        p.pins.gpio4,
        p.pins.gpio36,
        state.clone(),
        show,
        settings.box_cfg.clone(),
    )?;

    // The WiFi start draws the highest current. After a brownout, IO33 blinks fast before it, so
    // that a brownout loop shows. The DMX output already runs during the blink.
    if reset_reason == "brownout" {
        led::brownout_burst(&mut status_led);
    }

    let ssid = settings.ssid();
    let join = settings.join();
    let join_ssid = join.as_ref().map(|(s, _)| s.clone());
    let mut wifi = net::start_wifi(p.modem, sysloop.clone(), &ssid, &settings.password(), join)?;
    log::info!("WiFi \"{ssid}\" is on. The web page is at http://{AP_IP}");
    if let Some(join) = &join_ssid {
        log::info!("WiFi \"{join}\": the firmware joins this network");
    }
    // mDNS answers on all networks. Without it, the page is still at its IP addresses.
    let _mdns = start_mdns()
        .inspect_err(|e| log::warn!("mDNS is off: {e}"))
        .ok();

    let (eth, _osc) = net::start_ethernet(
        EthPins {
            mac: p.mac,
            rxd0: p.pins.gpio25,
            rxd1: p.pins.gpio26,
            crs_dv: p.pins.gpio27,
            mdc: p.pins.gpio23,
            txd1: p.pins.gpio22,
            tx_en: p.pins.gpio21,
            txd0: p.pins.gpio19,
            mdio: p.pins.gpio18,
            clk: p.pins.gpio0,
            osc_enable: p.pins.gpio16,
        },
        sysloop,
    )?;

    // The maintenance start: only the network runs, so that TLS gets enough heap.
    if install {
        log::info!("Firmware update: the firmware starts only the network for the download");
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let sta = wifi
                .sta_netif()
                .get_ip_info()
                .is_ok_and(|i| !i.ip.is_unspecified());
            let eth_ip = eth
                .netif()
                .get_ip_info()
                .is_ok_and(|i| !i.ip.is_unspecified() && !i.ip.is_link_local());
            if sta || eth_ip {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
        // TLS needs more stack than the main task has, so a thread with 12 KB does the download.
        let _ = crate::spawn(c"ota", 12 * 1024, || -> () { ota::install_and_restart() })?.join();
        // SAFETY: esp_restart has no preconditions. The join returns only after a panic of the thread.
        unsafe { sys::esp_restart() };
    }

    let midi_beats = midi::start(
        p.uart2,
        p.pins.gpio17,
        p.pins.gpio2,
        state.clone(),
        settings.midi.clone(),
        settings.scenes.clone(),
        #[cfg(feature = "dmx")]
        dmx_q.clone(),
        #[cfg(feature = "dmx")]
        settings.night(),
    )?;
    let device_number = settings.device_number.clone();
    let box_cfg = settings.box_cfg.clone();
    let mic_offset = settings.mic_offset();
    let settings = Arc::new(Mutex::new(settings));
    let (_server, web_beats) = webui::start(
        state.clone(),
        settings.clone(),
        #[cfg(feature = "dmx")]
        dmx_q.clone(),
    )?;
    let beat_out = BeatOut {
        #[cfg(feature = "dmx")]
        dmx: dmx_q.clone(),
        midi: midi_beats,
        page: web_beats,
    };
    // The Pro DJ Link master beats for the calibration of the mic.
    let mic_pdl = Arc::new(Queue::<midi::Beat>::new(16));
    // SAFETY: the MIDI UART no longer reads IO2. `midi::start` routed its receive input to a
    // constant level, so the mic clock is the only user of the pin.
    let mic_clk = unsafe { esp_idf_svc::hal::gpio::Gpio2::steal() };
    mic::start(
        state.clone(),
        p.i2s0,
        mic_clk,
        p.pins.gpio12,
        box_cfg,
        device_number.clone(),
        mic_pdl.clone(),
        beat_out.clone(),
        mic_offset,
    )?;
    let track_changes = tracks::start(state.clone())?;

    let _leds = led::start(PinDriver::output(p.pins.gpio32)?, status_led, state.clone())?;

    ui::start(
        p.i2c0,
        p.pins.gpio15,
        p.pins.gpio14,
        ui::Joystick {
            adc: p.adc1,
            x: p.pins.gpio39,
            y: p.pins.gpio35,
            sw: p.pins.gpio5,
        },
        state.clone(),
        settings.clone(),
    )?;

    prolink::spawn(
        state.clone(),
        device_number,
        move |beat| {
            beat_out.send(beat);
            let _ = mic_pdl.send_back(beat, 0);
        },
        move |track| {
            let _ = track_changes.send(track);
        },
    )?;

    // Art-Net and sACN need the network. The maintenance start does not get to this line.
    #[cfg(feature = "dmx")]
    {
        artnet::start(&state);
        sacn::start(&state);
    }

    // The web server and the receive threads run. A restart before this line makes the
    // bootloader start the previous app.
    ota::mark_valid();

    // Log each change of the Ethernet address. A cable to the XDJ-AZ without a DHCP server
    // gives a 169.254.x.x address after some seconds.
    log::info!("Ethernet is waiting for a cable and an address");
    let eth_mac = eth.netif().get_mac()?;
    let sta_mac = wifi.sta_netif().get_mac()?;
    // The link info is `Copy`, so it keeps the interface names as static text. The two leaks
    // happen once.
    let eth_name: &'static str = String::leak(eth.netif().get_name().to_string());
    let sta_name: &'static str = String::leak(wifi.sta_netif().get_name().to_string());
    #[cfg(feature = "dmx")]
    let ap_iface = artnet::Iface {
        netif: String::leak(wifi.ap_netif().get_name().to_string()),
        ip: AP_IP,
        prefix: 24,
        mac: wifi.ap_netif().get_mac()?,
        dhcp: false,
    };
    let mut last = (None, None);
    let mut next_heap_log = Instant::now();
    let mut heap_low = u32::MAX;
    let mut join_retry = JOIN_RETRY;
    let mut next_join = Instant::now() + join_retry;
    // The interface choice while Ethernet and the joined WiFi network both have an address.
    let mut use_sta = false;
    let mut quiet_since: Option<Instant> = None;
    let mut dwell = SWITCH_AFTER;
    loop {
        state.tracker.lock().unwrap().expire(state.now_ms());
        // Free the track data of a deck that left the network.
        let decks: Vec<u8> = state
            .tracker
            .lock()
            .unwrap()
            .decks()
            .iter()
            .map(|d| d.num)
            .collect();
        state
            .tracks
            .0
            .lock()
            .unwrap()
            .retain(|n, _| decks.contains(n));
        settings.lock().unwrap().save();
        // The `midi` thread must not wait for a flash write. Thus this loop writes the night
        // memory of the autopilot to NVS.
        #[cfg(feature = "dmx")]
        {
            let night = state.night.lock().unwrap().take();
            if let Some(bytes) = night {
                settings.lock().unwrap().save_night(&bytes);
            }
            // The OLED changed the driver of the lights. The store lock comes before the show
            // lock, as in `POST /show`. Thus the flash and the RAM hold the same show.
            if state.show_dirty.swap(false, Ordering::Relaxed) {
                let mut store = state.show_store.lock().unwrap();
                let show = state.show.lock().unwrap().clone();
                match store.as_mut().map(|s| s.save(&show)) {
                    Some(Ok(())) => log::info!("The box saved the DMX show"),
                    Some(Err(e)) => log::warn!("The firmware cannot save the show: {e:#}"),
                    None => log::warn!("No show partition. A restart loses the driver change."),
                }
            }
        }
        let mic_offset = state.mic_offset.lock().unwrap().take();
        if let Some(us) = mic_offset {
            settings.lock().unwrap().save_mic_offset(us);
        }
        // SAFETY: the heap calls only read counters.
        let (free, min, block) = unsafe {
            (
                sys::esp_get_free_heap_size(),
                sys::esp_get_minimum_free_heap_size(),
                sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_8BIT),
            )
        };
        // The time of this line in GET /log shows the event that used the heap in the last second.
        if min.saturating_add(HEAP_LOW_STEP) <= heap_low {
            heap_low = min;
            log::warn!(
                "Heap low point: {min} bytes. Now {free} bytes free, largest block {block} bytes"
            );
        }
        if Instant::now() >= next_heap_log {
            next_heap_log += Duration::from_secs(60);
            log::info!(
                "Up {} s. Heap: {free} bytes free, {min} bytes minimum, largest block {block} bytes",
                state.now_ms() / 1000
            );
        }
        // Each try scans all channels. During a scan, the access point and the Pro DJ Link beats
        // on WiFi lose packets. Thus the time between two tries doubles after each try, up to
        // JOIN_RETRY_MAX. While the firmware has the connection, the time is JOIN_RETRY again.
        if let Some(name) = join_ssid.as_deref().filter(|_| Instant::now() >= next_join) {
            if wifi.is_connected().unwrap_or(false) {
                join_retry = JOIN_RETRY;
            } else {
                join_retry = (join_retry * 2).min(JOIN_RETRY_MAX);
                log::info!(
                    "WiFi \"{name}\": the firmware tries to join. The next try is in {} s",
                    join_retry.as_secs()
                );
                if let Err(e) = wifi.connect() {
                    log::warn!("WiFi: the connection did not start: {e}");
                }
            }
            next_join = Instant::now() + join_retry;
        }

        let info = eth
            .netif()
            .get_ip_info()
            .ok()
            .filter(|i| !i.ip.is_unspecified());
        let eth_ip = info.map(|i| (i.ip, i.subnet.mask.0));
        let sta_info = join_ssid
            .as_ref()
            .and_then(|_| wifi.sta_netif().get_ip_info().ok())
            .filter(|i| !i.ip.is_unspecified());
        let sta_ip = sta_info.map(|i| i.ip);
        // After a reconnect, the next lost connection starts the back-off at JOIN_RETRY again.
        if sta_info.is_some() {
            join_retry = JOIN_RETRY;
            next_join = next_join.min(Instant::now() + JOIN_RETRY);
        }
        // The XDJ-AZ sends Pro DJ Link on one interface only. When it is also on the joined WiFi
        // network (for example with rekordbox), it can stop the packets on the cable. The virtual
        // CDJ then changes to the other interface after `dwell` without a player.
        // ponytail: the virtual CDJ tries the two interfaces in turn. If it changes too often,
        // read the interface of the players from an unbound keepalive socket.
        if info.is_some() && sta_info.is_some() {
            if !state.tracker.lock().unwrap().decks().is_empty() {
                quiet_since = None;
                dwell = SWITCH_AFTER;
            } else if quiet_since.get_or_insert_with(Instant::now).elapsed() >= dwell {
                let (from, to) = if use_sta {
                    (sta_name, eth_name)
                } else {
                    (eth_name, sta_name)
                };
                log::info!(
                    "No player on \"{from}\" for {} s. Pro DJ Link tries \"{to}\".",
                    dwell.as_secs()
                );
                use_sta = !use_sta;
                quiet_since = None;
                // Without a player on the two interfaces, the changes and their log lines become rare.
                dwell = (dwell * 2).min(SWITCH_AFTER_MAX);
            }
        } else {
            use_sta = false;
            quiet_since = None;
            dwell = SWITCH_AFTER;
        }
        let link = match (info, sta_info) {
            (Some(_), Some(i)) if use_sta => Some((sta_name, i, sta_mac)),
            (Some(i), _) => Some((eth_name, i, eth_mac)),
            (None, Some(i)) => Some((sta_name, i, sta_mac)),
            (None, None) => None,
        };
        *state.link.lock().unwrap() = link.map(|(netif, i, mac)| LinkInfo {
            netif,
            ip: i.ip,
            broadcast: broadcast(i.ip, i.subnet.mask.0),
            mac,
        });
        #[cfg(feature = "dmx")]
        {
            let iface = |netif, i: esp_idf_svc::ipv4::IpInfo, mac| artnet::Iface {
                netif,
                ip: i.ip,
                prefix: i.subnet.mask.0,
                mac,
                // Without a DHCP server, the address is a 169.254.x.x address of AutoIP.
                dhcp: !i.ip.is_link_local(),
            };
            *state.artnet_ifaces.lock().unwrap() = [
                info.map(|i| iface(eth_name, i, eth_mac)),
                sta_info.map(|i| iface(sta_name, i, sta_mac)),
                Some(ap_iface),
            ];
        }
        state
            .wifi_join_down
            .store(join_ssid.is_some() && sta_ip.is_none(), Ordering::Relaxed);
        led::update_code(&state);
        let now = (eth_ip.map(|(ip, _)| ip), sta_ip);
        if now != last {
            if now.0 != last.0 {
                match eth_ip {
                    Some((ip, prefix)) => {
                        log::info!("Ethernet address: {ip}");
                        if same_subnet(ip, AP_IP, 24) {
                            log::warn!(
                                "The Ethernet network uses the subnet of the WiFi network ({AP_IP}/24). \
                                 Replies can go out on the wrong port."
                            );
                        }
                        if sta_ip.is_some_and(|sta| same_subnet(ip, sta, prefix)) {
                            log::warn!(
                                "The Ethernet network and the joined WiFi network use one subnet. \
                                 Pro DJ Link uses only the Ethernet port."
                            );
                        }
                    }
                    None => log::info!("Ethernet has no address"),
                }
            }
            if now.1 != last.1 {
                let name = join_ssid.as_deref().unwrap_or_default();
                match sta_ip {
                    Some(ip) => {
                        log::info!(
                            "WiFi \"{name}\" address: {ip}. The web page is at http://{ip} and http://{}.local",
                            net::MDNS_NAME
                        );
                        if same_subnet(ip, AP_IP, 24) {
                            log::warn!(
                                "The WiFi network \"{name}\" uses the subnet of the own WiFi network \
                                 ({AP_IP}/24). The page can fail on one of the two networks."
                            );
                        }
                    }
                    None => log::info!("WiFi \"{name}\" is not connected"),
                }
            }
            let mut iface = now
                .0
                .map_or("Ethernet: no address".into(), |ip| format!("Ethernet {ip}"));
            if let Some(ip) = now.1 {
                iface.push_str(&format!(" · WiFi {ip}"));
            }
            *state.iface.lock().unwrap() = iface;
            last = now;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Restarts the firmware after 1 s. In that time, the page gets the reply and the last status.
pub fn restart_soon() -> std::io::Result<()> {
    spawn(c"restart", 2 * 1024, || {
        thread::sleep(Duration::from_secs(1));
        // SAFETY: esp_restart has no preconditions.
        unsafe { sys::esp_restart() }
    })
    .map(|_| ())
}

/// Starts a thread. `name` is also the FreeRTOS task name, which `GET /mem` shows.
///
/// Without the spawn configuration, each Rust thread has the task name "pthread". The thread has
/// priority 5 (CONFIG_PTHREAD_TASK_PRIO_DEFAULT), the priority of the HTTP server task. It runs on
/// the two cores.
pub fn spawn<F, T>(
    name: &'static CStr,
    stack_size: usize,
    f: F,
) -> std::io::Result<thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_rt(name, stack_size, 5, None, f)
}

/// Starts a thread like `spawn`, with the FreeRTOS priority `priority`. With `core`, the thread
/// runs only on that core.
///
/// The WiFi task runs on core 0. A time-critical thread uses core 1 and a priority above 5.
pub fn spawn_rt<F, T>(
    name: &'static CStr,
    stack_size: usize,
    priority: u8,
    core: Option<Core>,
    f: F,
) -> std::io::Result<thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    // The configuration applies to the threads that the calling thread starts. Reset it after
    // the start, so that no other thread gets this name.
    let _ = ThreadSpawnConfiguration {
        name: Some(name),
        priority,
        pin_to_core: core,
        ..Default::default()
    }
    .set();
    let handle = thread::Builder::new()
        .name(name.to_string_lossy().into_owned())
        .stack_size(stack_size)
        .spawn(f);
    let _ = ThreadSpawnConfiguration::default().set();
    handle
}

/// The time between two tries to join the WiFi network, after a lost connection.
const JOIN_RETRY: Duration = Duration::from_secs(30);
/// The longest time between two tries to join the WiFi network.
const JOIN_RETRY_MAX: Duration = Duration::from_secs(600);

/// The time without a player after which Pro DJ Link tries the other interface.
const SWITCH_AFTER: Duration = Duration::from_secs(5);

/// The longest time between two interface changes while no interface has a player.
const SWITCH_AFTER_MAX: Duration = Duration::from_secs(60);

/// Starts mDNS with the name `MDNS_NAME` and an HTTP service on port 80.
fn start_mdns() -> anyhow::Result<EspMdns> {
    let mut mdns = EspMdns::take()?;
    mdns.set_hostname(net::MDNS_NAME)?;
    mdns.add_service(None, "_http", "_tcp", 80, &[])?;
    Ok(mdns)
}

/// Returns `true` when `a` and `b` are in one subnet with a prefix of `prefix` bits.
fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0);
    u32::from(a) & mask == u32::from(b) & mask
}

/// The main loop logs a new heap low point when the minimum falls by this many bytes.
const HEAP_LOW_STEP: u32 = 2048;

/// The name of a reset reason of `esp_reset_reason`.
fn reset_reason(reason: sys::esp_reset_reason_t) -> &'static str {
    match reason {
        sys::esp_reset_reason_t_ESP_RST_POWERON => "power-on",
        sys::esp_reset_reason_t_ESP_RST_EXT => "external pin",
        sys::esp_reset_reason_t_ESP_RST_SW => "software restart",
        sys::esp_reset_reason_t_ESP_RST_PANIC => "panic",
        sys::esp_reset_reason_t_ESP_RST_INT_WDT => "interrupt watchdog",
        sys::esp_reset_reason_t_ESP_RST_TASK_WDT => "task watchdog",
        sys::esp_reset_reason_t_ESP_RST_WDT => "other watchdog",
        sys::esp_reset_reason_t_ESP_RST_BROWNOUT => "brownout",
        _ => "unknown",
    }
}

/// The broadcast address of the subnet of `ip` with a prefix of `prefix` bits.
fn broadcast(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    let host_bits = u32::MAX.checked_shr(u32::from(prefix)).unwrap_or(0);
    Ipv4Addr::from(u32::from(ip) | host_bits)
}
