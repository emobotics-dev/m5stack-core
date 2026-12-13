// SPDX-License-Identifier: MIT OR Apache-2.0
//! **Two boards testing each other's radio** — one is the AP, the other joins it.
//!
//! The rig has exactly two targets, so the WiFi path can be exercised without
//! any network to borrow and without credentials in the build: CoreS3 beacons a
//! soft-AP, Fire27 associates with it, and each side prints the other's MAC.
//!
//! Roles are fixed per board rather than configured, so the pair is
//! deterministic and `tools/hil-wifi-pair.sh` needs no arguments:
//!
//! | board  | role | proves it worked by printing |
//! |--------|------|------------------------------|
//! | CoreS3 | AP   | `wifi-pair: station joined <mac>` |
//! | Fire27 | STA  | `wifi-pair: associated with <ssid>` |
//!
//! Each line requires the *other* board to have done its half, which is the
//! point: neither can pass alone. That makes this the one test in the suite
//! that exercises association end to end — `esp-radio`'s controller, the
//! `Config::Station`/`Config::AccessPoint` split, `Ssid`/`Password`, and the
//! `Interface` singletons — with no external AP involved.
//!
//! It stops at the WiFi link deliberately. Giving the station an address would
//! need a DHCP *server* on the AP, which `embassy-net` does not provide; the
//! station therefore takes a static address so its stack comes up rather than
//! waiting forever on a DHCP lease that nothing will answer.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

extern crate alloc;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use m5stack_core::driver::radio::wifi;

esp_bootloader_esp_idf::esp_app_desc!();

/// The pair's network. Fixed, not configurable: both halves must agree, and a
/// build-time variable that only one board received is a silent no-association.
const PAIR_SSID: &str = "m5stack-hil-pair";
/// WPA2 needs at least 8 bytes. This network exists for the duration of a test
/// run on a bench, so the key is a constant rather than a secret.
const PAIR_PSK: &str = "m5stack-hil";
/// Beacon channel. 1 is the least likely to be quiet on a busy 2.4 GHz bench,
/// but any fixed choice beats letting the two sides scan the whole band. Only
/// the AP picks a channel; the station finds it by SSID.
#[cfg(feature = "cores3")]
const PAIR_CHANNEL: u8 = 1;

fn psk() -> wifi::AuthenticationMethodConfig {
    // A too-long key is a compile-time constant here, so this cannot fail in
    // practice; `expect` states that rather than hiding it behind `unwrap`.
    wifi::AuthenticationMethodConfig::Wpa2Personal(
        PAIR_PSK.try_into().expect("PAIR_PSK is a valid WPA2 key"),
    )
}

/// Only the AP names MACs — the station reports the network it joined.
#[cfg(feature = "cores3")]
fn mac(m: [u8; 6]) -> alloc::string::String {
    alloc::format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5]
    )
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(board, Default);

    let radio = match wifi::Wifi::new(board.wifi) {
        Ok(radio) => radio,
        Err(e) => {
            log::error!("wifi-pair: radio init failed: {:?}", e);
            return;
        }
    };

    // The access point spawns nothing: only the station runs a network stack.
    #[cfg(feature = "cores3")]
    let _ = spawner;
    #[cfg(feature = "cores3")]
    access_point(radio).await;
    #[cfg(feature = "fire27")]
    station(spawner, radio).await;
}

/// CoreS3: beacon the pair network and report every station that joins.
#[cfg(feature = "cores3")]
async fn access_point(radio: wifi::Wifi) -> ! {
    let settings = wifi::ApSettings {
        ssid: PAIR_SSID,
        auth: psk(),
        channel: PAIR_CHANNEL,
    };
    let mut ap = match radio.into_ap(settings) {
        Ok(ap) => ap,
        Err(e) => {
            log::error!("wifi-pair: AP start failed: {:?}", e);
            loop {
                Timer::after(Duration::from_secs(60)).await;
            }
        }
    };
    log::info!(
        "wifi-pair: AP up, ssid={} channel={} bssid={}",
        PAIR_SSID,
        PAIR_CHANNEL,
        mac(ap.mac_address())
    );

    loop {
        match ap.next_event().await {
            Ok(wifi::EventInfo::Connected(info)) => {
                log::info!("wifi-pair: station joined {}", mac(info.mac));
            }
            Ok(wifi::EventInfo::Disconnected(info)) => {
                log::info!("wifi-pair: station left {}", mac(info.mac));
            }
            Err(e) => log::warn!("wifi-pair: AP event error: {:?}", e),
        }
    }
}

/// Fire27: join the pair network. The BSP's runner owns association and logs
/// `WiFi associated:` itself; this adds the line naming which network, so the
/// transcript says what was joined and not merely that something was.
#[cfg(feature = "fire27")]
async fn station(spawner: Spawner, radio: wifi::Wifi) -> ! {
    // Static, because the AP runs no DHCP server: a `Dhcp` setup would leave
    // the stack waiting on a lease nothing will ever answer.
    let ip = wifi::IpSetup::Static(embassy_net::StaticConfigV4 {
        address: embassy_net::Ipv4Cidr::new(embassy_net::Ipv4Address::new(192, 168, 4, 2), 24),
        gateway: Some(embassy_net::Ipv4Address::new(192, 168, 4, 1)),
        dns_servers: heapless::Vec::new(),
    });

    let rng = esp_hal::rng::Rng::new();
    let seed = ((rng.random() as u64) << 32) | rng.random() as u64;
    let resources = static_cell::make_static!(embassy_net::StackResources::<3>::new());
    let creds = wifi::StaCredentials {
        ssid: PAIR_SSID,
        auth: psk(),
    };

    let (stack, _control, runner) = match radio.into_sta(creds, ip, seed, resources) {
        Ok(triple) => triple,
        Err(e) => {
            log::error!("wifi-pair: STA setup failed: {:?}", e);
            loop {
                Timer::after(Duration::from_secs(60)).await;
            }
        }
    };
    spawner.spawn(wifi::wifi_task(runner).expect("spawn wifi task"));
    log::info!("wifi-pair: joining ssid={}", PAIR_SSID);

    // Report from the LINK, not from a scan. Seeing the SSID in a scan would
    // only prove the AP is beaconing — a line this board could print with its
    // own association broken, which is the one kind of assertion worth nothing.
    // `is_link_up` on a station interface means associated.
    let mut announced = false;
    loop {
        Timer::after(Duration::from_secs(1)).await;
        let up = stack.is_link_up();
        if up && !announced {
            log::info!("wifi-pair: associated with {}", PAIR_SSID);
        } else if !up && announced {
            log::warn!("wifi-pair: link lost, runner will retry");
        }
        announced = up;
    }
}
