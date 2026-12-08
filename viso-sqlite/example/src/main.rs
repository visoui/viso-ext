//! Notes kept in SQLite through the `viso-sqlite` extension: the view
//! opens `notes.db`, migrates it, adds, ticks and clears notes, and reads
//! them back, all in `.vs`. They are still there at the next launch.

use viso::prelude::*;

struct Notes;

impl Application for Notes {
    fn new(_cx: &mut AppCx) -> Self {
        Notes
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("notes.vs")(cx);
    }
}

fn main() {
    viso::run::<Notes>();
}
