use super::tight_rects;
use ratatui::layout::Rect;

#[test]
fn border_hugs_shorter_body() {
    let rect = Rect::new(10, 5, 30, 12);
    let inner = Rect::new(11, 6, 28, 10);
    let (outer, body) = tight_rects(rect, inner, 4);
    assert_eq!(outer, Rect::new(10, 5, 30, 6));
    assert_eq!(body, Rect::new(11, 6, 28, 4));
}

#[test]
fn full_or_overflowing_body_keeps_slot() {
    let rect = Rect::new(0, 0, 30, 12);
    let inner = Rect::new(1, 1, 28, 10);
    assert_eq!(tight_rects(rect, inner, 10), (rect, inner));
    assert_eq!(tight_rects(rect, inner, 25), (rect, inner));
    assert_eq!(tight_rects(rect, inner, 0), (rect, inner));
}
