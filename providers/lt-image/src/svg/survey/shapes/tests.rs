use resvg::tiny_skia::PathSegment as Segment;
use resvg::usvg::roxmltree::Document;
use resvg::usvg::{self, Options, Tree};

use super::*;

const PERCENT: f32 = 100.0;

fn svg(body: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">{body}</svg>"#)
}

/// The survey's reading of the only element in `body`: its shape and path.
fn ours(body: &str) -> (Shape, Option<Path>) {
    let text = svg(body);
    let document = Document::parse(&text).unwrap();
    let node = document.root_element().first_element_child().unwrap();
    (
        shape(node, 12.0, PERCENT, u64::MAX),
        path(node, 12.0, PERCENT),
    )
}

/// The survey's count of the only element in `body`, its path not built.
fn shape_of(body: &str) -> Shape {
    let text = svg(body);
    let document = Document::parse(&text).unwrap();
    shape(
        document.root_element().first_element_child().unwrap(),
        12.0,
        PERCENT,
        u64::MAX,
    )
}

/// The path usvg converts the only element in `body` into.
fn theirs(body: &str) -> Option<Path> {
    let tree = Tree::from_str(&svg(body), &Options::default()).unwrap();
    tree.root().children().first().and_then(|node| match node {
        usvg::Node::Path(path) => Some(path.data().clone()),
        _ => None,
    })
}

/// Checks that the survey builds usvg's own path for `body` and counts
/// its parts, `covered` points of it within the element's own price.
fn exactly(body: &str, covered: u64) {
    let (shape, built) = ours(body);
    let usvg = theirs(body).unwrap();
    assert!(shape.exact, "{body}");
    assert_eq!(built.as_ref(), Some(&usvg), "{body}");
    let moves = usvg
        .segments()
        .filter(|segment| matches!(segment, Segment::MoveTo(_)))
        .count() as u64;
    assert_eq!(shape.moves, moves, "{body}");
    assert_eq!(
        shape.segments,
        usvg.segments().count() as u64 - moves,
        "{body}"
    );
    assert_eq!(
        shape.points,
        (usvg.points().len() as u64).saturating_sub(covered),
        "{body}"
    );
    let reach = usvg
        .points()
        .iter()
        .map(|point| point.x.abs().max(point.y.abs()))
        .fold(0.0, f32::max);
    assert!(
        shape.magnitude >= reach,
        "{body}: {} < {reach}",
        shape.magnitude
    );
    assert!(!shape.runaway);
}

#[test]
fn basic_shapes_are_built_as_usvg_builds_them() {
    for body in [
        r#"<rect x="1" y="2" width="30" height="40"/>"#,
        r#"<rect x="1" y="2" width="30" height="40" rx="5"/>"#,
        r#"<rect width="30" height="40" ry="5"/>"#,
        r#"<rect width="30" height="40" rx="5" ry="50"/>"#,
        r#"<rect width="30" height="40" rx="-5" ry="3"/>"#,
        r#"<rect width="30" height="40" rx="1e-45"/>"#,
        r#"<circle cx="50" cy="50" r="20"/>"#,
        r#"<circle cx="-50" cy="5e3" r="2000"/>"#,
        r#"<ellipse cx="50" cy="50" rx="20" ry="10"/>"#,
        r#"<ellipse cx="50" cy="50" rx="20"/>"#,
        r#"<ellipse cx="50" cy="50" rx="20" ry="-1"/>"#,
    ] {
        exactly(body, COVERED_POINTS);
    }
    exactly(
        r#"<line x1="1" y1="2" x2="30" y2="40" stroke="black"/>"#,
        COVERED_POINTS,
    );
    // What usvg does not draw, neither is counted.
    for body in [
        r#"<rect width="0" height="40"/>"#,
        r#"<rect width="30"/>"#,
        r#"<circle r="-1"/>"#,
        r#"<ellipse rx="1" ry="0"/>"#,
        r#"<polyline points="1 1"/>"#,
        r#"<path/>"#,
        r#"<g/>"#,
    ] {
        assert_eq!(theirs(body), None, "{body}");
        let (shape, built) = ours(body);
        assert_eq!(
            (shape.points, shape.segments, built),
            (0, 0, None),
            "{body}"
        );
    }
}

#[test]
fn paths_and_polylines_are_built_as_usvg_builds_them() {
    for body in [
        r#"<polyline points="0,0 10,10 20,0"/>"#,
        r#"<polygon points="0,0 10,10 20,0 5"/>"#,
        r#"<path d="M10 10 L20 20 H30 V40 Q50 50 60 40 T80 40 C90 50 95 50 99 40 S10 10 20 20 Z Z m5 5 l10 0 z l3 3"/>"#,
        r#"<path d="m10 10 h5 v5 q5 5 10 0 t10 0 c1 2 3 4 5 6 s1 2 3 4"/>"#,
        r#"<path d="M10 10 A20 30 15 1 0 50 60 a5 5 0 0 1 10 0 A0 5 0 0 1 70 70 A5 5 0 0 1 70 70"/>"#,
        r#"<path d="M0 0 A2000 1000 30 1 1 1 1"/>"#,
        r#"<path d="M0 0 L1 1 X 2 2"/>"#,
    ] {
        exactly(body, 0);
    }
}

#[test]
fn lengths_usvg_could_read_otherwise_are_bounded_not_exact() {
    for body in [
        r#"<rect width="10mm" height="40"/>"#,
        r#"<rect width="30" height="40" rx="2em"/>"#,
        r#"<circle r="50%"/>"#,
        r#"<ellipse rx="10" ry="1in"/>"#,
        r#"<line x2="1pt" y2="1pc" stroke="black"/>"#,
        r#"<rect width="30 " height="40"/>"#,
    ] {
        assert!(!shape_of(body).exact, "{body}");
    }
    // An unreadable length is zero to usvg too.
    assert!(shape_of(r#"<line x1="nonsense" x2="10" stroke="black"/>"#).exact);
    assert_eq!(read_attribute(r#"<rect x="-2em"/>"#, "x"), (-24.0, false));
    assert_eq!(read_attribute(r#"<rect x="50%"/>"#, "x"), (50.0, false));
}

fn read_attribute(body: &str, name: &str) -> (f32, bool) {
    let text = svg(body);
    let document = Document::parse(&text).unwrap();
    read(
        document.root_element().first_element_child().unwrap(),
        name,
        12.0,
        PERCENT,
    )
}

#[test]
fn arcs_are_counted_as_kurbo_divides_them_and_huge_ones_run_away() {
    for (radius, sweep) in [
        (0.01, 0.1),
        (1.0, PI),
        (10.0, 2.0 * PI),
        (1e6, 1.0),
        (1e30, 2.0 * PI),
    ] {
        let arc = Arc {
            center: kurbo::Point::ZERO,
            radii: Vec2::new(radius, radius / 2.0),
            start_angle: 0.0,
            sweep_angle: sweep,
            x_rotation: 0.0,
        };
        let mut divided = 0u64;
        if radius < 1e9 {
            arc.to_cubic_beziers(ARC_TOLERANCE, |_, _, _| divided += 1);
            assert_eq!(curves(&arc), divided, "{radius} {sweep}");
        } else {
            assert!(curves(&arc) > MAX_ARC_CURVES);
        }
    }
    for body in [
        r#"<circle r="1e30"/>"#,
        r#"<rect width="1e30" height="1e30" rx="1e29"/>"#,
        r#"<path d="M0 0 A1e30 1e30 0 1 1 1e30 0 L5 5"/>"#,
    ] {
        assert!(shape_of(body).runaway, "{body}");
    }
    // A wide arc of a small sweep is a single curve, and one whose sweep is
    // lost to rounding none.
    let small = shape_of(r#"<path d="M0 0 A1e6 1e6 0 0 1 1 0"/>"#);
    assert_eq!((small.runaway, small.segments), (false, 1));
    let lost = shape_of(r#"<path d="M0 0 A1e30 1e30 0 1 1 1 0"/>"#);
    assert_eq!((lost.runaway, lost.segments), (false, 0));
}

#[test]
fn counting_stops_past_the_points_asked_for() {
    let text = svg(r#"<path d="M0 0 L1 1 L2 2 L3 3 L4 4"/>"#);
    let document = Document::parse(&text).unwrap();
    let node = document.root_element().first_element_child().unwrap();
    let shape = shape(node, 12.0, PERCENT, 2);
    assert_eq!((shape.points, shape.segments), (3, 2));
    // `1.5.5` is two numbers; a close is a segment.
    let (dot, _) = ours(r#"<path d="M1.5.5z"/>"#);
    assert_eq!(
        (dot.points, dot.moves, dot.segments, dot.magnitude),
        (1, 1, 1, 1.5)
    );
}
