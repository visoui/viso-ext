fn main() {
    viso_open::Uri::new("tel:+86 0400 000 000")
        .action("ACTION_DIAL")
        .open()
        .unwrap();
}
