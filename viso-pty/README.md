# viso-pty

[![crates.io](https://img.shields.io/crates/v/viso-pty.svg)](https://crates.io/crates/viso-pty)
[![docs.rs](https://docs.rs/viso-pty/badge.svg)](https://docs.rs/viso-pty)
[![license](https://img.shields.io/crates/l/viso-pty.svg)](#license)

A pseudo-terminal and the child process on it.

`spawn` opens a pseudo-terminal of a size in cells, starts a program on
its far side as a session leader with it as its controlling terminal, and
hands back the `Pty` (write the user's input, resize, kill, wait) and an
`Output` that reads what the program writes — on a background thread,
since a read blocks until the program writes or exits.

* **Unix** (macOS, Linux, the BSDs, Android): `openpty`, a child that calls
  `setsid` and takes the terminal with `TIOCSCTTY`, `TIOCSWINSZ` to resize.
* **Windows**: a ConPTY (`CreatePseudoConsole`) on two pipes, the child
  started with it in its attribute list; `ResizePseudoConsole` to resize.

The output ends (a read returns 0) once the program and every process it
left holding the terminal have exited.

## Installation

```toml
[dependencies]
viso-pty = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
