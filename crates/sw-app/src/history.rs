//! Undo and redo of region edits: whole region lists, remembered each time an
//! edit is finished (not at every step of a drag).

use sw_core::Region;

const DEPTH: usize = 200;

#[derive(Default)]
pub struct History {
    undo: Vec<Vec<Region>>,
    redo: Vec<Vec<Region>>,
    /// The regions as of the last finished edit.
    current: Vec<Region>,
}

impl History {
    /// Starts over with these regions (another song, or another beat grid).
    pub fn reset(&mut self, regions: &[Region]) {
        *self = History { current: regions.to_vec(), ..Default::default() };
    }

    /// Remembers a finished edit, if anything changed.
    pub fn settle(&mut self, regions: &[Region]) {
        if self.current != regions {
            self.undo.push(std::mem::replace(&mut self.current, regions.to_vec()));
            if self.undo.len() > DEPTH {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Puts `regions` back to before the last edit; false if there is none.
    pub fn undo(&mut self, regions: &mut Vec<Region>) -> bool {
        self.settle(regions);
        let Some(before) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(&mut self.current, before.clone()));
        *regions = before;
        true
    }

    pub fn redo(&mut self, regions: &mut Vec<Region>) -> bool {
        self.settle(regions);
        let Some(after) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(&mut self.current, after.clone()));
        *regions = after;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_and_redo_walk_through_the_edits() {
        let mut regions = Vec::new();
        let mut h = History::default();
        h.reset(&regions);
        assert!(!h.undo(&mut regions));
        regions.push(Region::new(1, 0.0, 1.0, vec!["bass".into()]));
        h.settle(&regions);
        h.settle(&regions); // nothing new
        regions[0].end = 2.0; // not settled yet: undo still takes it back on its own
        assert!(h.undo(&mut regions));
        assert_eq!(regions[0].end, 1.0);
        assert!(h.undo(&mut regions));
        assert!(regions.is_empty() && !h.can_undo() && h.can_redo());
        assert!(h.redo(&mut regions) && h.redo(&mut regions));
        assert_eq!(regions[0].end, 2.0);
        // a new edit ends the redo chain
        assert!(h.undo(&mut regions));
        regions.clear();
        h.settle(&regions);
        assert!(!h.redo(&mut regions) && regions.is_empty());
    }
}
