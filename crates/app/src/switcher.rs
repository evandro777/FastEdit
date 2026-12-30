use super::*;

#[derive(Default)]
pub(super) struct Switcher {
    recent: Vec<u64>,
    pending: Vec<u64>,
    selected: usize,
}

impl Switcher {
    fn track(&mut self, tabs: &Tabs) -> bool {
        let active = tabs.docs().get(tabs.active_index()).map(|d| d.id);
        self.recent.retain(|id| tabs.index_of(*id).is_some());
        if let Some(id) = active.filter(|id| self.recent.first() != Some(id)) {
            self.recent.retain(|other| *other != id);
            self.recent.insert(0, id);
        }
        self.pending
            .get(self.selected)
            .is_some_and(|id| self.pending.first().copied() != active || tabs.index_of(*id).is_none())
    }

    pub(super) fn update(&mut self, tabs: &Tabs, ui: &Main) {
        if self.track(tabs) {
            self.cancel(ui);
        }
    }

    fn step(&mut self, tabs: &Tabs, forward: bool) {
        if self.pending.is_empty() {
            if tabs.len() < 2 {
                return;
            }
            self.pending.clone_from(&self.recent);
            // Restored or recovered documents may have never been shown.
            for doc in tabs.docs() {
                if !self.recent.contains(&doc.id) {
                    self.pending.push(doc.id);
                }
            }
            self.selected = 1;
        } else {
            let n = self.pending.len();
            loop {
                self.selected = (self.selected + if forward { 1 } else { n - 1 }) % n;
                if tabs.index_of(self.pending[self.selected]).is_some() {
                    break;
                }
            }
        }
    }

    pub(super) fn cycle(&mut self, tabs: &Tabs, ui: &Main, forward: bool) {
        let opening = self.pending.is_empty();
        self.step(tabs, forward);
        if self.pending.is_empty() {
            return;
        }
        ui.set_switcher_index(self.selected as i32);
        if opening {
            let tabs_model = ui.get_tabs();
            let rows = self
                .pending
                .iter()
                .filter_map(|id| tabs.index_of(*id).and_then(|i| tabs_model.row_data(i)))
                .collect();
            ui.set_switcher_tabs(model(rows));
        }
    }

    pub(super) fn cancel(&mut self, ui: &Main) {
        self.pending.clear();
        ui.set_switcher_tabs(Default::default());
    }

    fn target(&self, tabs: &Tabs) -> Option<usize> {
        let current = tabs.docs().get(tabs.active_index())?.id;
        let selected = *self.pending.get(self.selected)?;
        if self.pending[0] != current || selected == current {
            return None;
        }
        tabs.index_of(selected)
    }
}

pub(super) fn finish(app: &mut App, ui: &Main, picked: Option<usize>) {
    if let Some(row) = picked {
        app.switcher.selected = row;
    }
    let target = app.switcher.target(&app.tabs);
    app.switcher.cancel(ui);
    if let Some(index) = target {
        activate(app, ui, index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three_tabs() -> (Tabs, Switcher) {
        let mut tabs = Tabs::default();
        let mut switcher = Switcher::default();
        for _ in 0..3 {
            tabs.add(Doc::untitled(80));
            switcher.track(&tabs);
        }
        (tabs, switcher)
    }

    #[test]
    fn cycling_keeps_the_active_tab_until_release_and_wraps_both_ways() {
        let (mut tabs, mut switcher) = three_tabs();
        tabs.activate(0);
        switcher.track(&tabs);
        switcher.step(&tabs, true);
        assert_eq!(switcher.target(&tabs), Some(2));
        switcher.step(&tabs, false);
        assert_eq!(switcher.target(&tabs), None);
        switcher.step(&tabs, false);
        assert_eq!(switcher.target(&tabs), Some(1));
        switcher.step(&tabs, true);
        assert_eq!(switcher.target(&tabs), None);
        switcher.step(&tabs, true);
        assert_eq!(switcher.target(&tabs), Some(2));
        assert_eq!(tabs.active_index(), 0);
    }

    #[test]
    fn selection_survives_reordering_and_invalidates_on_external_changes() {
        let (mut tabs, mut switcher) = three_tabs();
        switcher.step(&tabs, true);
        tabs.move_tab(1, 0);
        assert!(!switcher.track(&tabs));
        assert_eq!(switcher.target(&tabs), Some(0));
        tabs.activate(1);
        assert!(switcher.track(&tabs));
        assert_eq!(switcher.target(&tabs), None);

        let (mut tabs, mut switcher) = three_tabs();
        switcher.step(&tabs, true);
        tabs.dismiss(1);
        assert!(switcher.track(&tabs));
        assert_eq!(switcher.target(&tabs), None);
    }
}
