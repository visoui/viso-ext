fn main() {
    viso_open::Uri::new("https://github.com/visoui/viso-ext")
        .action("ACTION_VIEW")
        .open()
        .unwrap();
}
