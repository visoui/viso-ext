//! Lists the codes in the image files named on the command line.
//!
//! ```text
//! cargo run -p viso-scanner --example scan -- ticket.png label.jpg
//! ```

use std::future::Future;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use viso_scanner::{Reply, read_image};

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("usage: scan <image>...");
        std::process::exit(2);
    }
    for path in paths {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                println!("{path}: {error}");
                continue;
            }
        };
        match wait(read_image(bytes, &[])) {
            Ok(codes) if codes.is_empty() => println!("{path}: no code"),
            Ok(codes) => {
                for code in codes {
                    let [a, _, c, _] = code.corners;
                    println!(
                        "{path}: {} {:?} from ({:.0}, {:.0}) to ({:.0}, {:.0})",
                        code.format.as_str(),
                        code.text,
                        a.x,
                        a.y,
                        c.x,
                        c.y
                    );
                }
            }
            Err(error) => println!("{path}: {error}"),
        }
    }
}

/// The answer of `reply`, polled until it comes; at most half a minute.
fn wait<T>(mut reply: Reply<T>) -> viso_scanner::ServiceResult<T> {
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..3000 {
        if let Poll::Ready(answer) = std::pin::Pin::new(&mut reply).poll(&mut cx) {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(viso_scanner::ServiceError::TimedOut)
}
