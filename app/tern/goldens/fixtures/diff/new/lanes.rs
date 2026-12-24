//! Lane layout for the commit graph.

use std::collections::HashMap;

/// A commit's place in the graph: its row and lane, and
/// whether it merges other lanes into its own.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub row: usize,
    pub lane: usize,
    pub merge: bool,
}

/// Assigns every commit a lane; a commit continues its first child's lane.
pub fn layout(parents: &[Vec<usize>]) -> Vec<Place> {
    let mut waiting: HashMap<usize, usize> = HashMap::new();
    let mut places = Vec::with_capacity(parents.len());
    for (row, ps) in parents.iter().enumerate() {
        let lane = waiting.remove(&row).unwrap_or(0);
        for &p in ps {
            waiting.entry(p).or_insert(lane);
        }
        places.push(Place { row, lane, merge: ps.len() > 1 });
    }
    places
}

/// The colors lanes cycle through.
pub const COLORS: [u32; 3] = [0x4f8cff, 0x2fbf71, 0xf5a524];
