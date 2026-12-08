//! The tray icon, drawn at whatever size Windows asks for: a network drive with a status
//! light (green connected, amber starting or reconnecting, grey offline, red failed). It
//! is plain pixels, so it is drawn and tested anywhere; `tray.rs` hands them to Windows.

use crate::app::Health;

const DARK: u32 = 0x40_4448;
const BODY: u32 = 0xE6_E8EB;

/// The status light's colour, as 0xRRGGBB.
pub fn status_color(health: Health) -> u32 {
    match health {
        Health::Connected => 0x2E_A043,
        Health::Starting | Health::Reconnecting => 0xE3_A008,
        Health::Offline => 0x8C_959F,
        Health::Failed => 0xD1_242F,
    }
}

fn in_round_rect(x: f32, y: f32, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

fn in_circle(x: f32, y: f32, (cx, cy): (f32, f32), r: f32) -> bool {
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// The colour at a point of an icon `s` wide, if any: the topmost shape there.
fn shade(x: f32, y: f32, s: f32, light: u32) -> Option<u32> {
    let line = (s / 16.0).max(1.0);
    let body = (s * 0.06, s * 0.22, s * 0.94, s * 0.70);
    let radius = s * 0.12;
    let led = (s * 0.74, (body.1 + body.3) / 2.0);
    let led_r = s * 0.13;
    let layers = [
        (in_circle(x, y, led, led_r), light),
        (in_circle(x, y, led, led_r + line * 0.8), DARK),
        (in_round_rect(x, y, body, radius), BODY),
        (in_round_rect(x, y, (body.0 - line, body.1 - line, body.2 + line, body.3 + line), radius + line), DARK),
        // The stem and the bar beneath a network drive.
        (x >= s * 0.5 - line && x <= s * 0.5 + line && y >= body.3 && y <= s * 0.90, DARK),
        (x >= s * 0.22 && x <= s * 0.78 && y >= s * 0.90 - line && y <= s * 0.90 + line, DARK),
    ];
    layers.iter().find(|(inside, _)| *inside).map(|&(_, color)| color)
}

/// The icon as `size * size` pixels, top row first, each 0xAARRGGBB with straight alpha,
/// smoothed by sampling each pixel 4 x 4 times.
pub fn draw(size: u32, light: u32) -> Vec<u32> {
    const SAMPLES: u32 = 4;
    let s = size as f32;
    let mut pixels = Vec::with_capacity((size * size) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut covered) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = px as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    if let Some(color) = shade(x, y, s, light) {
                        r += (color >> 16) & 0xff;
                        g += (color >> 8) & 0xff;
                        b += color & 0xff;
                        covered += 1;
                    }
                }
            }
            pixels.push(if covered == 0 {
                0
            } else {
                let alpha = covered * 255 / (SAMPLES * SAMPLES);
                (alpha << 24) | ((r / covered) << 16) | ((g / covered) << 8) | (b / covered)
            });
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_shows_its_state_at_every_size() {
        for size in [16, 20, 24, 32, 48] {
            for health in [Health::Connected, Health::Reconnecting, Health::Offline, Health::Failed] {
                let pixels = draw(size, status_color(health));
                assert_eq!(pixels.len(), (size * size) as usize);
                assert_eq!(pixels[0], 0, "a transparent corner");
                let s = size as f32;
                let (x, y) = ((s * 0.74) as usize, ((s * 0.22 + s * 0.70) / 2.0) as usize);
                assert_eq!(pixels[y * size as usize + x], 0xff00_0000 | status_color(health), "{size} {health:?}");
                let middle = pixels[(size as usize / 2) * size as usize + (size as usize * 3 / 10)];
                assert_eq!(middle, 0xff00_0000 | BODY, "the drive's face at {size}");
            }
        }
    }
}
