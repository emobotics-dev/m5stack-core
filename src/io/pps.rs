// SPDX-License-Identifier: MIT OR Apache-2.0
use embassy_time::{Duration, Instant, Ticker, Timer, with_timeout};

use crate::driver::pps::PpsDriver;
pub use crate::driver::pps::{PpsError, PpsRunningMode};
use crate::io::shared_i2c::SharedI2cBus;

pub struct PpsReadings {
    pub voltage: f32,
    pub current: f32,
    pub temperature: f32,
    pub input_voltage: f32,
    pub running_mode: PpsRunningMode,
    /// Readings rejected as invalid since boot. Rides along on the next good
    /// batch so a consumer can log it: rejections are otherwise visible only
    /// on the console, which is not attached in the field.
    pub rejected: u32,
}

pub struct PpsSetpoint {
    pub current_limit: Option<f32>,
    pub voltage_limit: Option<f32>,
    pub enabled: Option<bool>,
}

pub struct PpsResources {
    pub i2c: &'static SharedI2cBus,
}

const PPS_LOOP_TIME_MS: u64 = 500;

/// Input-voltage-only poll period.
///
/// That reading is the host's over-voltage protection input and it is ONE
/// 4-byte register (`0x14 PSU_VIN_READBACK`), about 200 us of bus time at
/// 400 kHz. The full cycle reads five registers and writes any pending
/// setpoint, which is why it stays at [`PPS_LOOP_TIME_MS`] — but there is no
/// reason for the protection input to wait on it.
///
/// What sets the number is detection latency. A bus running away (a BMS
/// disconnect, a blown fuse between alternator and battery) has to be caught
/// before the hardware layers act, and those are a fuse in seconds and a TVS
/// clamp in tens of seconds; 100 ms leaves an order of magnitude.
const PPS_FAST_POLL_MS: u64 = 100;

/// Full cycles are this many fast ticks apart, so the setpoint cadence stays
/// exactly [`PPS_LOOP_TIME_MS`].
const FAST_TICKS_PER_FULL: u32 = (PPS_LOOP_TIME_MS / PPS_FAST_POLL_MS) as u32;

/// The first read can legitimately miss: nothing sequences our first
/// transaction against the module's own power-up.
const PROBE_ATTEMPTS: u32 = 3;

async fn read_pps(pps: &mut PpsDriver) -> Result<PpsReadings, PpsError> {
    let voltage = pps.get_voltage().await?;
    let current = pps.get_current().await?;
    let temperature = pps.get_temperature().await?;
    let input_voltage = pps.get_input_voltage().await?;
    let running_mode = pps.get_running_mode().await?;
    Ok(PpsReadings {
        voltage,
        current,
        temperature,
        input_voltage,
        running_mode,
        rejected: 0, // stamped by the caller, which owns the count
    })
}

async fn write_pps(pps: &mut PpsDriver, setpoint: &PpsSetpoint) -> Result<(), PpsError> {
    debug!(
        "write_pps: cl: {:?} vl: {:?} enabled: {:?}",
        setpoint.current_limit, setpoint.voltage_limit, setpoint.enabled
    );
    if let Some(cl) = setpoint.current_limit {
        pps.set_current(cl).await?;
    }
    if let Some(vl) = setpoint.voltage_limit {
        pps.set_voltage(vl).await?;
    }
    if let Some(en) = setpoint.enabled {
        pps.enable(en).await?;
    }
    Ok(())
}

async fn poll_pps(
    pps: &mut PpsDriver,
    on_read: fn(&PpsReadings),
    get_setpoint: fn() -> PpsSetpoint,
    rejected: u32,
) -> Result<(), PpsError> {
    let setpoint = get_setpoint();
    write_pps(pps, &setpoint).await?;
    let mut readings = read_pps(pps).await?;
    readings.rejected = rejected;
    on_read(&readings);
    Ok(())
}

/// Full PPS loop: 500ms ticker, 1500ms timeout, and a consecutive-error budget
/// the task stops itself on.
///
/// On a bench with no module the probe NACKs to exhaustion, the loop spends the
/// budget, and the task returns. **Not a failure** — the budget exists so a
/// wedged PPS cannot keep the bus hot forever; other tasks keep running.
/// `examples/probe_pps.rs` drives exactly this.
///
/// Counting the log lines: exhaustion reports at `error!` (the retry guard is
/// `attempt < PROBE_ATTEMPTS`), and the budget ends one past its threshold
/// because `error_count` is tested after the increment.
pub async fn pps_loop(
    resources: PpsResources,
    on_read: fn(&PpsReadings),
    get_setpoint: fn() -> PpsSetpoint,
    on_input_voltage: fn(f32),
) {
    let mut pps = PpsDriver::new(resources.i2c, 0x35);
    pps.enable(false).await.ok();

    // Not fatal on failure: the loop below reaches the same verdict via the
    // normal error path. This just says why in one line instead of ten NACKs.
    for attempt in 1..=PROBE_ATTEMPTS {
        match pps.probe().await {
            Ok(_) => break,
            Err(err) if attempt < PROBE_ATTEMPTS => {
                warn!(
                    "PPS probe attempt {}/{} failed: {}",
                    attempt, PROBE_ATTEMPTS, err
                );
                Timer::after(Duration::from_millis(PPS_LOOP_TIME_MS)).await;
            }
            Err(err) => {
                error!(
                    "PPS did not identify itself in {} attempts: {}",
                    PROBE_ATTEMPTS, err
                );
            }
        }
    }

    let mut ticker = Ticker::every(Duration::from_millis(PPS_FAST_POLL_MS));
    let mut error_count = 0;
    let mut rejected: u32 = 0;
    let mut tick: u32 = 0;
    // Fast-read misses, COUNTED rather than logged per occurrence: a `debug!`
    // here is invisible unless the consumer happens to enable this module's
    // directive, and "no misses" from a channel nobody listens to reads
    // exactly like a healthy bus. The full cycle reports the delta at `warn!`,
    // so a miss is observable by default and a storm is still one line per
    // 500 ms.
    let mut fast_misses: u32 = 0;
    let mut fast_misses_reported: u32 = 0;
    loop {
        let loop_start = Instant::now();
        // Between full cycles, read the protection input on its own.
        tick = tick.wrapping_add(1);
        if tick % FAST_TICKS_PER_FULL != 0 {
            // One period, not a multiple of it: a single-register read is
            // ~200 us of bus time, so a read that cannot finish inside its own
            // slot has already missed it, and a longer deadline would let ONE
            // stuck read outlast a consumer's staleness window by itself.
            match with_timeout(
                Duration::from_millis(PPS_FAST_POLL_MS),
                pps.get_input_voltage(),
            )
            .await
            {
                Ok(Ok(v)) => on_input_voltage(v),
                // A miss here does NOT spend the error budget: the full cycle
                // decides whether the module is reachable, and the host's own
                // staleness window decides when a gap in this reading matters.
                // Spending it here would let a bus hiccup retire the task.
                Ok(Err(_)) | Err(_) => fast_misses = fast_misses.saturating_add(1),
            }
            ticker.next().await;
            continue;
        }
        if fast_misses != fast_misses_reported {
            warn!(
                "PPS fast read missed {} of the last {} ({} total)",
                fast_misses - fast_misses_reported,
                FAST_TICKS_PER_FULL - 1,
                fast_misses
            );
            fast_misses_reported = fast_misses;
        }
        let timeout_result = with_timeout(
            Duration::from_millis(PPS_LOOP_TIME_MS * 3),
            poll_pps(&mut pps, on_read, get_setpoint, rejected),
        )
        .await;
        match timeout_result {
            Ok(poll_result) => match poll_result {
                Ok(_) => {
                    error_count = 0;
                }
                // Off the budget: spending it here would turn a rare rejected
                // sample into a permanently dead PPS task.
                Err(err) if err.is_transient() => {
                    rejected = rejected.saturating_add(1);
                    warn!("PPS reading rejected ({} total): {}", rejected, err);
                }
                Err(err) => {
                    warn!("PPS error: {}", err);
                    error_count += 1;
                    if error_count > 10 {
                        error!("stopping PPS task after 10 consecutive errors");
                        break;
                    }
                }
            },
            Err(err) => {
                error!("timeout in io i2c loop: {:?}", err);
                ticker.reset_at(Instant::now() - Duration::from_millis(PPS_LOOP_TIME_MS));
            }
        }
        let loop_time = loop_start.elapsed();
        debug!("io loop time: {:?} ms", loop_time.as_millis());
        ticker.next().await;
    }
}
