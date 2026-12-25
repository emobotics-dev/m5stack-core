// SPDX-License-Identifier: MIT OR Apache-2.0
//! Join a Wi-Fi network named at build time, with an address from its DHCP server.

use embassy_executor::Spawner;
use embassy_net::{Config, Stack, StackResources};
use esp_hal::{peripherals::WIFI, rng::Rng};
use esp_radio::wifi::AuthenticationMethodConfig;
use esp32_platform_radio::wifi::{Role, Settings, start};
use static_cell::make_static;

/// `None` without an SSID, or if the radio did not come up (logged). No password
/// means an open network.
pub fn join(
    spawner: Spawner,
    wifi: WIFI<'static>,
    ssid: Option<&str>,
    password: Option<&str>,
) -> Option<Stack<'static>> {
    let Some(ssid) = ssid else {
        log::info!("WiFi disabled (set WIFI_SSID/WIFI_PASSWORD to enable)");
        return None;
    };
    let auth = match password.map(TryInto::try_into).transpose() {
        Ok(None) => AuthenticationMethodConfig::Open,
        Ok(Some(key)) => AuthenticationMethodConfig::Wpa2Personal(key),
        Err(e) => {
            log::warn!("WiFi password rejected: {e:?}");
            return None;
        }
    };
    let settings = Settings {
        role: Role::Join,
        ssid,
        auth,
        channel: 0,
        country: *b"01",
        max_tx_power: None,
    };
    let rng = Rng::new();
    let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());
    let sockets = make_static!(StackResources::<3>::new());
    let stack = start(spawner, wifi, &settings, sockets, seed, |_| {
        Config::dhcpv4(embassy_net::DhcpConfig::default())
    })
    .inspect_err(|e| log::warn!("WiFi init failed: {e:?}"))
    .ok()?;
    spawner.spawn(log_address(stack).expect("spawned once"));
    Some(stack)
}

#[embassy_executor::task]
async fn log_address(stack: Stack<'static>) {
    stack.wait_config_up().await;
    if let Some(config) = stack.config_v4() {
        log::info!("WiFi: got IP {}", config.address);
    }
}
