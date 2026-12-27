use super::{app::Panel, editor::Editor};

pub(super) struct Tab {
    pub id: usize,
    pub editor: Editor,
    pub panel: Panel,
    pub show_draft_hint: bool,
    pub draft_hint_offset: usize,
}

#[derive(Default)]
pub(super) struct Tabs {
    pub items: Vec<Tab>,
    pub active: usize,
    next_id: usize,
}

impl Tabs {
    pub fn current(&self) -> Option<&Tab> {
        self.items.get(self.active)
    }

    pub fn current_mut(&mut self) -> Option<&mut Tab> {
        self.items.get_mut(self.active)
    }

    pub fn open(&mut self) {
        self.next_id += 1;
        self.active = self.items.len();
        self.items.push(Tab {
            id: self.next_id,
            editor: Editor::new(),
            panel: Panel::draft(),
            show_draft_hint: true,
            draft_hint_offset: 0,
        });
    }

    pub fn select(&mut self, id: usize) -> bool {
        let Some(index) = self.items.iter().position(|tab| tab.id == id) else {
            return false;
        };
        self.active = index;
        true
    }

    pub fn step(&mut self, forward: bool) -> bool {
        let len = self.items.len();
        if len < 2 {
            return false;
        }
        self.active = (self.active + if forward { 1 } else { len - 1 }) % len;
        true
    }

    pub fn close(&mut self, id: usize) -> bool {
        let Some(index) = self.items.iter().position(|tab| tab.id == id) else {
            return false;
        };
        self.items.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.items.len().saturating_sub(1));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_tabs_keeps_the_active_tab_and_does_not_reuse_ids() {
        let mut tabs = Tabs::default();
        tabs.open();
        tabs.open();
        tabs.open();
        assert!(tabs.close(1));
        assert_eq!(tabs.current().unwrap().id, 3);
        assert!(tabs.select(2));
        assert!(tabs.close(2));
        assert_eq!(tabs.current().unwrap().id, 3);
        assert!(tabs.close(3));
        assert!(tabs.current().is_none());
        tabs.open();
        assert_eq!(tabs.current().unwrap().id, 4);
    }
}
