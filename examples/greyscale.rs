// SPDX-License-Identifier: MIT OR Apache-2.0
//! Grey-scale checkerboard for judging the panel's tone response by eye (#97).
//!
//! Fills the screen with an 8x4 grid of 40x60 tiles covering **all 32 neutral
//! greys the shipped pixel format can express**, laid out so neighbours always
//! come from opposite halves of the range — a checkerboard, so a step that has
//! collapsed into its neighbour is obvious rather than something you have to
//! hunt for in a smooth ramp.
//!
//! ## Why 32 and not 64
//!
//! The ILI9342 datasheet (V007, "320RGBx240 Resolution and 262K color") offers
//! three pixel formats: 12-bit 4-4-4, 16-bit 5-6-5, and 18-bit 6-6-6. 262K is
//! the panel's ceiling, so 6 bits per channel — 64 neutral steps — is what the
//! glass can actually show. The BSP drives it in RGB565, where red and blue
//! carry only 5 bits, so a neutral grey needs `r == b` and `g == 2*r` and there
//! are exactly 32 of them. Rendering 64 here would emit duplicate pairs and
//! invite the reader to judge steps that were never sent.
//!
//! Reaching the full 64 means moving the whole pipeline to 18-bit
//! (`ILI9342CRgb666`), which is a separate change from gamma — see #97.
//!
//! ## What to look for
//!
//! Tile 0 is black and tile 31 is white. With the gamma and power registers
//! programmed (`board::display::M5Ili9342cRgb565`) the dark tiles should be
//! genuinely dark and each step distinguishable from its neighbour. The defect
//! this example was written for shows up as the low tiles all sitting at a
//! similar mid-grey, with the visible steps crowded into the top of the range.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]

#[path = "common/mod.rs"]
mod common;

extern crate alloc;

use crate::common::board;
use crate::common::helpers::{H, STRIP_BYTES, STRIP_H, W};
use embassy_executor::Spawner;
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::Text,
};
use lcd_async::raw_framebuf::RawFrameBuf;
use static_cell::make_static;

esp_bootloader_esp_idf::esp_app_desc!();

/// Tiles across and down: 8 * 4 = 32, one per available neutral grey.
const COLS: usize = 8;
const ROWS: usize = 4;
const TILE_W: usize = W / COLS; // 40
const TILE_H: usize = H / ROWS; // 60

/// The `n`-th neutral grey in RGB565, `n` in `0..32`.
///
/// Green gets twice the code value because it has one more bit; that is what
/// makes the result neutral rather than a green or magenta cast. The panel
/// expands both back to 6 bits internally.
fn grey(n: u8) -> Rgb565 {
    Rgb565::new(n, n * 2, n)
}

/// Grey level for the tile at `(col, row)`.
///
/// Raster order would put neighbouring levels side by side, where a missing
/// step is nearly invisible. Instead the dark half fills the "black" squares of
/// the checkerboard and the light half the "white" ones, so every tile borders
/// tiles ~16 levels away and all 32 levels still appear exactly once.
fn level_at(col: usize, row: usize) -> u8 {
    let i = row * COLS + col;
    let half = (i / 2) as u8;
    if (col + row).is_multiple_of(2) {
        half
    } else {
        16 + half
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    common::boot!(spawner, board, Default);

    let (mut display, _i2c) = board::init_display(board.spi2, board.i2c0).await;
    let strip_buf: &'static mut [u8; STRIP_BYTES] = make_static!([0u8; STRIP_BYTES]);

    let label = MonoTextStyle::new(&FONT_6X10, Rgb565::RED);

    // Same strip-at-a-time path the other display examples use: the DMA source
    // has to live in internal RAM, so one 320x40 buffer is reused down the
    // screen rather than allocating a full frame.
    for strip in 0..(H / STRIP_H) {
        let y0 = strip * STRIP_H;
        {
            let mut fb = RawFrameBuf::<Rgb565, _>::new(&mut strip_buf[..], W, STRIP_H);
            for row in 0..ROWS {
                for col in 0..COLS {
                    let n = level_at(col, row);
                    Rectangle::new(
                        Point::new((col * TILE_W) as i32, (row * TILE_H) as i32 - y0 as i32),
                        Size::new(TILE_W as u32, TILE_H as u32),
                    )
                    .into_styled(PrimitiveStyle::with_fill(grey(n)))
                    .draw(&mut fb)
                    .ok();

                    // The numeral is drawn in a colour no tile uses, so it stays
                    // legible on both the darkest and the lightest squares.
                    let label_text = alloc::format!("{n}");
                    Text::new(
                        &label_text,
                        Point::new(
                            (col * TILE_W + 3) as i32,
                            (row * TILE_H + 10) as i32 - y0 as i32,
                        ),
                        label,
                    )
                    .draw(&mut fb)
                    .ok();
                }
            }
        }
        display
            .show_raw_data(0, y0 as u16, W as u16, STRIP_H as u16, strip_buf)
            .await
            .ok();
    }

    log::info!("greyscale: 32 neutral steps drawn, 8x4 tiles of {TILE_W}x{TILE_H}");

    // Nothing to service — hold the image so the panel can be photographed.
    core::future::pending::<()>().await;
}
