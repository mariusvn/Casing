//! Map view: centre in Mercator metres and a stepped zoom like JOSM (one wheel notch = one step).

use egui::{Pos2, Rect};

/// Mercator metres per point at zoom step 0 (one 256-pt tile covers the world).
const METRES_PER_POINT_AT_STEP_0: f64 = 2.0 * std::f64::consts::PI * osm::EARTH_RADIUS_METRES / 256.0;
/// Two steps per tile level: each step is ×√2, even steps are tile levels (sharp imagery).
pub const STEPS_PER_LEVEL: i32 = 2;
pub const MAX_STEP: i32 = 24 * STEPS_PER_LEVEL;

#[derive(Clone)]
pub struct View {
    /// Mercator metres.
    pub center: [f64; 2],
    pub zoom_step: i32,
    /// Screen area of the map, in points.
    pub rect: Rect,
    /// Pixels per point.
    pub pixels_per_point: f32,
}

impl Default for View {
    fn default() -> Self {
        View { center: osm::latlon_to_mercator(46.5, 2.5), zoom_step: 6 * STEPS_PER_LEVEL, rect: Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0)), pixels_per_point: 1.0 }
    }
}

impl View {
    /// Mercator metres per point.
    pub fn mercator_metres_per_point(&self) -> f64 {
        METRES_PER_POINT_AT_STEP_0 * 2f64.powf(-(self.zoom_step as f64) / STEPS_PER_LEVEL as f64)
    }

    pub fn to_screen(&self, mercator: [f64; 2]) -> Pos2 {
        let metres_per_point = self.mercator_metres_per_point();
        let screen_center = self.rect.center();
        Pos2::new(
            screen_center.x + ((mercator[0] - self.center[0]) / metres_per_point) as f32,
            screen_center.y - ((mercator[1] - self.center[1]) / metres_per_point) as f32,
        )
    }

    pub fn latlon_to_mercator(&self, screen: Pos2) -> [f64; 2] {
        let metres_per_point = self.mercator_metres_per_point();
        let screen_center = self.rect.center();
        [self.center[0] + (screen.x - screen_center.x) as f64 * metres_per_point, self.center[1] - (screen.y - screen_center.y) as f64 * metres_per_point]
    }

    /// Zooms by `steps`, keeping the point under `anchor` fixed.
    pub fn zoom_at(&mut self, steps: i32, anchor: Pos2) {
        let before = self.latlon_to_mercator(anchor);
        self.zoom_step = (self.zoom_step + steps).clamp(0, MAX_STEP);
        let after = self.latlon_to_mercator(anchor);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }

    /// Moves the map with a screen drag of `delta` points.
    pub fn pan_points(&mut self, delta: egui::Vec2) {
        let metres_per_point = self.mercator_metres_per_point();
        self.center[0] -= delta.x as f64 * metres_per_point;
        self.center[1] += delta.y as f64 * metres_per_point;
    }

    /// Largest zoom step that shows the whole Mercator box [minx, miny, maxx, maxy].
    pub fn fit(&mut self, bbox: [f64; 4]) {
        self.center = [(bbox[0] + bbox[2]) / 2.0, (bbox[1] + bbox[3]) / 2.0];
        let (width, height) = ((bbox[2] - bbox[0]).max(1.0), (bbox[3] - bbox[1]).max(1.0));
        // 10 % margin around the box
        let needed_metres_per_point = (width / self.rect.width() as f64).max(height / self.rect.height() as f64) * 1.1;
        self.zoom_step = ((METRES_PER_POINT_AT_STEP_0 / needed_metres_per_point).log2() * STEPS_PER_LEVEL as f64).floor().clamp(0.0, 40.0) as i32;
    }

    /// Visible Mercator box [minx, miny, maxx, maxy].
    pub fn visible(&self) -> [f64; 4] {
        let min_corner = self.latlon_to_mercator(self.rect.left_bottom());
        let max_corner = self.latlon_to_mercator(self.rect.right_top());
        [min_corner[0], min_corner[1], max_corner[0], max_corner[1]]
    }

    /// Real-world metres per point at the view centre.
    pub fn metres_per_point(&self) -> f64 {
        self.mercator_metres_per_point() / osm::mercator_scale_factor(self.center)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_anchor() {
        let mut view = View::default();
        view.zoom_step = 30;
        let anchor = Pos2::new(123.0, 77.0);
        let anchor_mercator = view.latlon_to_mercator(anchor);
        view.zoom_at(3, anchor);
        let anchor_after = view.to_screen(anchor_mercator);
        assert!((anchor_after - anchor).length() < 1e-3);
    }
}
