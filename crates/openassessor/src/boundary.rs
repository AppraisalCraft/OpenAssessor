use geo::coordinate_position::{CoordPos, coord_pos_relative_to_ring};
use geo::{
    BooleanOps, Coord, Distance, Euclidean, GeoNum, InteriorPoint, Kernel, LineString, MapCoords,
    MultiPolygon, Orientation, Point, Polygon, coord,
};

const METERS_PER_DEGREE: f64 = 111_320.0;

/// A parcel's shape in degrees. ArcGIS does not say which ring is a shell and which a hole, so each
/// ring is its own polygon here and the even-odd rule decides what is inside.
#[derive(Debug, Clone, PartialEq)]
pub struct Boundary(MultiPolygon<f64>);

impl Boundary {
    /// Positions are `[longitude, latitude]`. `None` when any ring is unusable.
    pub fn from_esri_rings(rings: &[Vec<[f64; 2]>]) -> Option<Boundary> {
        if rings.is_empty() {
            return None;
        }
        rings
            .iter()
            .map(|ring| usable_ring(ring).map(|ring| Polygon::new(ring, vec![])))
            .collect::<Option<Vec<_>>>()
            .map(|polygons| Boundary(MultiPolygon(polygons)))
    }

    /// True on any ring's edge, or strictly inside an odd number of rings.
    pub fn covers(&self, latitude: f64, longitude: f64) -> bool {
        let point = coord! { x: longitude, y: latitude };
        let mut inside = false;
        for ring in self.rings() {
            match coord_pos_relative_to_ring(point, ring) {
                CoordPos::OnBoundary => return true,
                CoordPos::Inside => inside = !inside,
                CoordPos::Outside => {}
            }
        }
        inside
    }

    /// Distance to the nearest edge, or 0 when the point is covered.
    pub fn distance_meters(&self, latitude: f64, longitude: f64) -> f64 {
        if self.covers(latitude, longitude) {
            return 0.0;
        }
        let meters_per_longitude = METERS_PER_DEGREE * latitude.to_radians().cos();
        self.rings()
            .map(|ring| {
                let meters_from_point = ring.map_coords(|position| {
                    coord! {
                        x: (position.x - longitude) * meters_per_longitude,
                        y: (position.y - latitude) * METERS_PER_DEGREE,
                    }
                });
                Euclidean.distance(&Point::new(0.0, 0.0), &meters_from_point)
            })
            .fold(f64::INFINITY, f64::min)
    }

    /// Some `[longitude, latitude]` inside.
    pub fn interior_point(&self) -> Option<[f64; 2]> {
        let none = MultiPolygon::new(Vec::new());
        let with_holes = self.0.iter().fold(none, |shape, ring| shape.xor(ring));
        let point = with_holes.interior_point()?;
        Some([point.x(), point.y()])
    }

    fn rings(&self) -> impl Iterator<Item = &LineString<f64>> {
        self.0.iter().map(Polygon::exterior)
    }
}

fn usable_ring(ring: &[[f64; 2]]) -> Option<LineString<f64>> {
    let positions: Vec<Coord<f64>> = ring.iter().map(|&position| position.into()).collect();
    // NaN and infinities are in neither range.
    let in_range = positions.iter().all(|position| {
        (-180.0..=180.0).contains(&position.x) && (-90.0..=90.0).contains(&position.y)
    });
    let first = *positions.first()?;
    if !in_range || positions.last() != Some(&first) {
        return None;
    }
    // A position off the line through two others also proves there are three distinct ones.
    let second = *positions.iter().find(|position| **position != first)?;
    let has_area = positions.iter().any(|&position| {
        <f64 as GeoNum>::Ker::orient2d(first, second, position) != Orientation::Collinear
    });
    has_area.then_some(LineString(positions))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::ops::Range;

    use super::*;

    /// A clockwise rectangle.
    pub(crate) fn ring(longitudes: Range<f64>, latitudes: Range<f64>) -> Vec<[f64; 2]> {
        vec![
            [longitudes.start, latitudes.start],
            [longitudes.start, latitudes.end],
            [longitudes.end, latitudes.end],
            [longitudes.end, latitudes.start],
            [longitudes.start, latitudes.start],
        ]
    }

    fn shape(rings: &[Vec<[f64; 2]>]) -> Boundary {
        Boundary::from_esri_rings(rings).unwrap()
    }

    #[test]
    fn hole_before_its_shell() {
        let parcel = shape(&[ring(0.4..0.6, 0.4..0.6), ring(0.0..1.0, 0.0..1.0)]);
        assert!(!parcel.covers(0.5, 0.5));
        assert!(parcel.covers(0.2, 0.2));
        let [x, y] = parcel.interior_point().unwrap();
        assert!(parcel.covers(y, x));
    }

    #[test]
    fn island_in_a_hole_any_winding() {
        let parcel = shape(&[
            ring(0.0..1.0, 0.0..1.0),
            ring(0.2..0.8, 0.2..0.8),
            ring(0.4..0.6, 0.4..0.6),
        ]);
        assert!(parcel.covers(0.5, 0.5));
        assert!(!parcel.covers(0.3, 0.3));
        assert!(parcel.covers(0.1, 0.1));
    }

    #[test]
    fn second_part_and_shared_edge() {
        assert!(shape(&[ring(0.0..1.0, 0.0..1.0), ring(2.0..3.0, 0.0..1.0)]).covers(0.5, 2.5));
        assert!(shape(&[ring(0.0..1.0, 0.0..1.0)]).covers(0.5, 1.0));
        assert!(shape(&[ring(1.0..2.0, 0.0..1.0)]).covers(0.5, 1.0));
    }

    #[test]
    fn unusable_rings() {
        assert!(Boundary::from_esri_rings(&[]).is_none());
        let projected = ring(-13626000.0..-13625900.0, 4548000.0..4548100.0);
        let mut open = ring(0.0..1.0, 0.0..1.0);
        open.pop();
        for unusable in [
            projected,
            open,
            vec![[0.0, 0.0], [1.0, 1.0], [0.0, 0.0], [0.0, 0.0]],
            vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [0.0, 0.0]],
            vec![],
            vec![[0.0, 0.0], [f64::NAN, 1.0], [1.0, 0.0], [0.0, 0.0]],
        ] {
            assert!(
                Boundary::from_esri_rings(&[ring(0.0..1.0, 0.0..1.0), unusable.clone()]).is_none(),
                "{unusable:?}"
            );
        }
    }

    #[test]
    fn bow_tie_is_accepted() {
        let parcel = shape(&[vec![
            [0.0, 0.0],
            [1.0, 1.0],
            [1.0, 0.0],
            [0.0, 1.0],
            [0.0, 0.0],
        ]]);
        assert!(parcel.covers(0.5, 0.9));
        assert!(!parcel.covers(0.9, 0.5));
    }

    #[test]
    fn distance_to_the_edge() {
        let square = shape(&[ring(0.0..1.0, 0.0..1.0)]);
        assert_eq!(square.distance_meters(0.5, 0.5), 0.0);
        let outside = square.distance_meters(0.5, 1.00001);
        assert!((1.0..1.2).contains(&outside), "{outside}");
    }
}
