//! The activity bar's icons: drawn for their 24 px box on a 24 x 24 cell grid, filling about
//! 20 of the cells, with a stroke that suits that size. The small icons of the same name
//! (`super::draw`) keep their own shapes, which are made for 16 px.

use super::{Icon, ink, ink::Ink};
use ferrum_gfx::{Color, Rect, Scene};

/// The icon box's side in the activity bar, in unzoomed px.
pub const SIZE: f32 = 24.0;

/// The stroke in logical px, before it is rounded to whole device pixels.
const STROKE: f32 = 1.4;

/// Draw `icon` in the box `r`. An icon without a drawing of its own here uses the common one.
pub fn draw(scene: &mut Scene, icon: Icon, r: Rect, c: Color) {
    let stroke = STROKE * r.w.min(r.h) / SIZE;
    if icon == Icon::LiveShare {
        return ink::live_share_with(Ink::with_grid(scene, r, c, 16.0, stroke));
    }
    if !matches!(icon, Icon::Files | Icon::Search | Icon::SourceControl | Icon::Extensions | Icon::Lock | Icon::Gear) {
        return super::draw(scene, icon, r, c);
    }
    let mut k = Ink::with_grid(scene, r, c, 24.0, stroke);
    match icon {
        Icon::Files => {
            // the front page, and what shows of the page behind it
            k.rect(3.0, 7.0, 15.0, 22.0, 2.0);
            for (x0, y0, x1, y1) in [(0.0, 0.0, 24.0, 6.0), (16.0, 6.0, 24.0, 24.0)] {
                k.clipped(x0, y0, x1, y1, |k| k.rect(8.0, 2.0, 21.0, 18.0, 2.0));
            }
        }
        Icon::Search => {
            k.rect(3.0, 3.0, 17.0, 17.0, 7.0);
            k.ln_w(15.0, 15.0, 21.5, 21.5, 1.2);
        }
        Icon::SourceControl => {
            for (x, y) in [(7.0, 5.0), (7.0, 19.0), (17.0, 8.0)] {
                k.rect(x - 3.0, y - 3.0, x + 3.0, y + 3.0, 3.0);
            }
            k.vl(6.5, 8.0, 16.0);
            // from the branch's end, round a corner, back to the trunk
            k.ln(17.0, 11.0, 16.6, 12.6);
            k.ln(16.6, 12.6, 15.6, 13.6);
            k.ln(15.6, 13.6, 14.0, 14.0);
            k.ln(14.0, 14.0, 7.0, 14.0);
        }
        Icon::Extensions => {
            // three blocks in place and a fourth being added
            k.rect(2.0, 4.0, 11.0, 13.0, 1.0);
            k.rect(2.0, 13.0, 11.0, 22.0, 1.0);
            k.rect(11.0, 13.0, 20.0, 22.0, 1.0);
            k.rect(14.0, 2.0, 22.0, 10.0, 1.0);
        }
        Icon::Lock => {
            // the body with its keyhole; the shackle's legs go into the body
            k.rect(4.0, 11.0, 20.0, 22.0, 2.0);
            k.clipped(0.0, 0.0, 24.0, 11.0, |k| k.rect(7.0, 2.0, 17.0, 18.0, 5.0));
            k.fill(11.0, 14.0, 13.0, 19.0, 1.0);
        }
        Icon::Gear => {
            k.rect(9.0, 9.0, 15.0, 15.0, 3.0);
            k.rect(5.0, 5.0, 19.0, 19.0, 7.0);
            for i in 0..8 {
                let (sn, cs) = (i as f32 * std::f32::consts::TAU / 8.0).sin_cos();
                k.ln_w(12.0 + cs * 7.0, 12.0 + sn * 7.0, 12.0 + cs * 10.0, 12.0 + sn * 10.0, 1.8);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_gfx::Size;

    fn shape(icon: Icon, scale: f32) -> String {
        let mut sc = Scene::new(Size::new(64.0, 64.0), scale);
        draw(&mut sc, icon, Rect::new(8.0, 8.0, SIZE, SIZE), Color::WHITE);
        format!("{:?}", sc.inspect())
    }

    #[test]
    fn every_side_bar_icon_is_its_own_shape() {
        let all = [Icon::Files, Icon::AgentSpark, Icon::Search, Icon::SourceControl, Icon::Extensions, Icon::Lock, Icon::LiveShare, Icon::Gear];
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for (i, a) in all.iter().enumerate() {
                for b in &all[i + 1..] {
                    assert_ne!(shape(*a, scale), shape(*b, scale), "{a:?} and {b:?} at scale {scale}");
                }
            }
        }
    }
}
