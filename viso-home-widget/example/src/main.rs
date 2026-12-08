//! A step counter's widget, through the `viso-home-widget` extension: at
//! launch a picture of the sky with a timeline (the morning's count now,
//! the evening's from a minute on), then the view's buttons show the
//! count, ask to place the widget and run a Live Activity.

use std::time::{Duration, SystemTime};

use viso::prelude::*;
use viso_home_widget::{Color, Content, TEMPLATE, Timeline, Widgets};

const SKY: &[u8] = include_bytes!("../assets/sky.png");

struct Steps;

impl Application for Steps {
    fn new(_cx: &mut AppCx) -> Self {
        let white = Color::rgb(255, 255, 255);
        let morning = Content::new()
            .title("Morning")
            .value("2 310")
            .subtitle("steps so far")
            .image(SKY)
            .foreground(white)
            .link("steps://morning");
        let evening = Content::new()
            .title("Evening")
            .value("9 874")
            .subtitle("a good day")
            .background(Color::rgb(0x31, 0x1B, 0x92))
            .foreground(white)
            .link("steps://evening");
        let timeline =
            Timeline::now(morning).then(SystemTime::now() + Duration::from_secs(60), evening);
        // Not waited for: the system draws it when it can.
        let _ = Widgets::new().set_timeline(TEMPLATE, &timeline);
        Steps
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("steps.vs")(cx);
    }
}

fn main() {
    viso::run::<Steps>();
}
