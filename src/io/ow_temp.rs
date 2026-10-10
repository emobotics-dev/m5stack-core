// SPDX-License-Identifier: MIT OR Apache-2.0
use embassy_time::{Duration, Ticker};
use esp_hal::{Async, gpio::AnyPin, peripherals::RMT, rmt::ChannelCreator};

use crate::driver::ds18b20::{Ds18b20Driver, Error};

/// What [`ow_loop`] needs: something that becomes a driver.
///
/// Two shapes implement it, because the RMT has two possible owners. An app
/// that drives nothing else with the RMT passes [`OnewireResources`] and the
/// peripheral goes here whole; an app that also drives the SK6812 bars passes
/// [`OnewireChannels`] from [`crate::board::rmt::RmtChannels`] and the two
/// share the peripheral. Same loop either way — the choice is the board's and
/// the application's, not this layer's.
pub trait IntoOnewireDriver {
    fn into_driver(self) -> Result<Ds18b20Driver, Error>;
}

/// The whole RMT peripheral plus the bus pin.
pub struct OnewireResources<'a> {
    pub rmt: RMT<'a>,
    pub pin: AnyPin<'a>,
}

impl OnewireResources<'static> {
    pub fn into_driver(self) -> Result<Ds18b20Driver, Error> {
        Ds18b20Driver::new(self.rmt, self.pin)
    }
}

impl IntoOnewireDriver for OnewireResources<'static> {
    fn into_driver(self) -> Result<Ds18b20Driver, Error> {
        OnewireResources::into_driver(self)
    }
}

/// One TX and one RX channel plus the bus pin, leaving the rest of the RMT for
/// another consumer.
pub struct OnewireChannels {
    pub tx: ChannelCreator<'static, Async, 0>,
    pub rx: ChannelCreator<'static, Async, { crate::board::rmt::OW_RX }>,
    pub pin: AnyPin<'static>,
}

impl IntoOnewireDriver for OnewireChannels {
    fn into_driver(self) -> Result<Ds18b20Driver, Error> {
        Ds18b20Driver::with_channels(self.tx, self.rx, self.pin)
    }
}

const TEMP_LOOP_TIME_MS: u64 = 3000;

/// 3s ticker, reads all sensors, calls on_temperatures with slice of (address, temp).
pub async fn ow_loop(resources: impl IntoOnewireDriver, on_temperatures: fn(&[(u64, f32)])) {
    let Ok(mut ow) = resources.into_driver() else {
        error!("failed to init OneWire bus - pull-up resistor present?");
        return;
    };

    let mut ticker = Ticker::every(Duration::from_millis(TEMP_LOOP_TIME_MS));
    loop {
        debug!("reading temperatures");
        // Collected inside the arm, so the read's borrow of `ow` ends before
        // the error path touches it again.
        let mut buf: heapless::Vec<(u64, f32), 2> = heapless::Vec::new();
        // The read's borrow of `ow` has to end before the error path can touch
        // it again, so the outcome is reduced to an owned `Option<Error>` here
        // rather than handled inside the match.
        let failure = match ow.read_all_temperatures().await {
            Ok(temperatures) => {
                for (addr, temp) in temperatures {
                    debug!("temperature of {}C from sensor 0x{:x}", temp, addr.0);
                    if buf.push((addr.0, temp)).is_err() {
                        warn!("more than 2 sensors, ignoring extras");
                        break;
                    }
                }
                None
            }
            Err(e) => Some(e),
        };
        if let Some(e) = failure {
            // Log and keep going, rather than terminating. A bus error is
            // usually about the WIRING -- a pin swapped, a sensor shorting
            // the line, a connector unplugged -- and returning here meant
            // one bad read at boot silenced temperatures for the whole
            // power cycle, with a single line to say why. The error names
            // the failure (no presence pulse, a line that never released,
            // a CRC fault) and repeats every cycle while it persists, so
            // plugging a sensor in recovers by itself.
            error!(
                "OneWire bus error, retrying in {} ms: {:?}",
                TEMP_LOOP_TIME_MS, e
            );
            // The cached addresses, and the power mode found with them,
            // described a bus that was working; after a fault neither can
            // be assumed.
            ow.forget_addresses();
        }
        // An empty slice on a failed read is the point: the consumer clears its
        // fields, so a lost sensor reads as absent rather than as its last
        // value held for ever.
        on_temperatures(buf.as_slice());
        ticker.next().await;
    }
}
