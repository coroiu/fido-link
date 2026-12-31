//! The menu, as `Menu.dc.html` in `.planning/design/project/` draws it. For now
//! its content only demonstrates [`crate::ui`].

use alloc::format;
use alloc::vec;

use crate::input::Touch;
use crate::scene::{Frame, Ink};
use crate::ui::{Gesture, Gestures, List, Row, Stack, TouchButton};

/// Closes the root screen, goes back from the others.
const BACK: TouchButton = TouchButton::new(2, 142, 70, 16, Ink::Ground, Ink::Request);
const LIST_TOP: i32 = 18;
const LIST_HEIGHT: i32 = 122;
const DEMO_ITEMS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Id {
    Root,
    ListDemo,
}

struct Page {
    id: Id,
    list: List,
}

impl Page {
    fn new(id: Id) -> Self {
        let rows = match id {
            Id::Root => vec![Row::new("LIST DEMO", "")],
            Id::ListDemo => (1..=DEMO_ITEMS)
                .map(|i| Row::new(format!("ITEM {i}"), "OFF"))
                .collect(),
        };
        Self {
            id,
            list: List::new(LIST_TOP, LIST_HEIGHT, rows),
        }
    }

    fn title(&self) -> &'static str {
        match self.id {
            Id::Root => "MENU",
            Id::ListDemo => "LIST DEMO",
        }
    }
}

/// Closed until tapped.
#[derive(Default)]
pub struct Menu {
    pages: Stack<Page>,
    gestures: Gestures,
}

impl Menu {
    /// The showing screen's title, or `None` while closed.
    pub fn title(&self) -> Option<&'static str> {
        self.pages.top().map(Page::title)
    }

    pub fn close(&mut self) {
        self.pages.clear();
        self.gestures.cancel();
    }

    pub fn touch(&mut self, touch: Touch) {
        let Some(gesture) = self.gestures.feed(touch) else {
            return;
        };
        let Some(page) = self.pages.top_mut() else {
            if matches!(gesture, Gesture::Tap(_)) {
                self.pages.push(Page::new(Id::Root));
            }
            return;
        };
        match gesture {
            Gesture::Drag { from, dy } => page.list.drag(from, dy),
            Gesture::Tap(at) if BACK.hit(at) => {
                self.pages.pop();
            }
            Gesture::Tap(at) => {
                let Some(index) = page.list.hit(at) else {
                    return;
                };
                match page.id {
                    Id::Root => self.pages.push(Page::new(Id::ListDemo)),
                    Id::ListDemo => {
                        if let Some(row) = page.list.rows.get_mut(index) {
                            let next = if row.value == "ON" { "OFF" } else { "ON" };
                            row.value = next.into();
                        }
                    }
                }
            }
        }
    }

    /// Covers the whole frame. Draws nothing but the background while closed.
    pub fn draw(&self, frame: &mut Frame) {
        frame.fill(Ink::Bg);
        let Some(page) = self.pages.top() else {
            return;
        };
        let pressed = self.gestures.pressed();
        page.list.draw(frame, pressed);
        frame.rect(0, 0, 74, 16, Ink::Ground);
        let title = page.title();
        frame.text_at(
            title,
            37 - (title.len() as i32 * 4 - 1) / 2,
            6,
            Ink::Gold,
            1,
        );
        let back = if self.pages.depth() > 1 {
            "< BACK"
        } else {
            "CLOSE"
        };
        BACK.draw(frame, back, pressed);
    }
}

#[cfg(test)]
mod tests {
    use embedded_graphics::geometry::Point;

    use super::*;

    fn tap(menu: &mut Menu, x: i32, y: i32) {
        menu.touch(Touch::Down(Point::new(x, y)));
        menu.touch(Touch::Up(Point::new(x, y)));
    }

    #[test]
    fn opens_navigates_and_closes() {
        let mut menu = Menu::default();
        assert_eq!(menu.title(), None);
        tap(&mut menu, 111, 240);
        assert_eq!(menu.title(), Some("MENU"));
        tap(&mut menu, 111, 81);
        assert_eq!(menu.title(), Some("LIST DEMO"));
        tap(&mut menu, 111, 450);
        assert_eq!(menu.title(), Some("MENU"));
        tap(&mut menu, 111, 450);
        assert_eq!(menu.title(), None);
    }

    #[test]
    fn a_tap_changes_the_row_and_a_drag_does_not() {
        let mut menu = Menu::default();
        tap(&mut menu, 111, 240);
        tap(&mut menu, 111, 81);
        let value = |menu: &Menu, i: usize| menu.pages.top().map(|p| p.list.rows[i].value.clone());
        tap(&mut menu, 111, 81);
        assert_eq!(value(&menu, 0).as_deref(), Some("ON"));
        menu.touch(Touch::Down(Point::new(111, 141)));
        menu.touch(Touch::Move(Point::new(111, 101)));
        menu.touch(Touch::Up(Point::new(111, 101)));
        assert_eq!(value(&menu, 1).as_deref(), Some("OFF"));
        assert_eq!(menu.pages.top().map(|p| p.list.scroll()), Some(40));
    }
}
