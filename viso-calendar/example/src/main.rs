//! The user's events of the coming week and their open reminders, through
//! the `viso-calendar` extension's `viso::calendar` library, with buttons
//! that add an event an hour from now and a reminder due tomorrow.

use viso::prelude::*;

struct Agenda;

impl Application for Agenda {
    fn new(_cx: &mut AppCx) -> Self {
        Agenda
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("agenda.vs")(cx);
    }
}

fn main() {
    viso::run::<Agenda>();
}
