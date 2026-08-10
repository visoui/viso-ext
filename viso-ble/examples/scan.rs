//! Scan for nearby BLE devices, then connect to the first connectable one and
//! read its name and battery level.
//!
//! Run with:
//!
//! ```sh
//! cargo run -p viso-ble --example scan
//! ```
//!
//! Each operation hands back a `Reply` that a task awaits; this command-line
//! example has no task runtime, so it waits on each reply in turn. Continuous
//! feeds (scan results, notifications, state changes) are delivered to a
//! callback for as long as the returned `Subscription` is held.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::mpsc;
use std::task::{Context, Poll, Wake};
use std::time::Duration;

use viso_ble::{AdapterState, Bluetooth, ScanFilter, ScanResult, ServiceResult};

fn main() -> ServiceResult<()> {
    let bt = Bluetooth::new();

    if !wait(bt.is_supported())? {
        eprintln!("此设备不支持蓝牙低功耗 (BLE)。");
        return Ok(());
    }

    // The adapter must be on before we can scan.
    match wait(bt.adapter_state())? {
        AdapterState::PoweredOn => {}
        other => {
            eprintln!("蓝牙适配器未就绪：{other:?}");
            return Ok(());
        }
    }

    // Collect scan results over a short window. The callback runs on a platform
    // thread, so hand results back through a channel.
    let (tx, rx) = mpsc::channel::<ScanResult>();
    wait(bt.start_scan(ScanFilter::default()))?;
    let subscription = wait(bt.watch_scan_results(move |result| {
        let _ = tx.send(result);
    }))?;

    println!("正在扫描 5 秒……");
    std::thread::sleep(Duration::from_secs(5));

    // Dropping the subscription stops delivery; also stop the scanner.
    drop(subscription);
    wait(bt.stop_scan())?;

    // Pick the strongest connectable device we heard.
    let mut best: Option<ScanResult> = None;
    while let Ok(result) = rx.try_recv() {
        let name = result.adv_name.as_deref().unwrap_or("(无名称)");
        println!(
            "  发现设备 {} “{}” rssi={} dBm 可连接={}",
            result.device_id.0, name, result.rssi, result.connectable
        );
        if result.connectable && best.as_ref().is_none_or(|b| result.rssi > b.rssi) {
            best = Some(result);
        }
    }

    let Some(target) = best else {
        println!("未发现可连接的设备。");
        return Ok(());
    };

    // ── Connect and read name + battery (设备名 / 电量) ──────────────────────
    println!("\n正在连接 {} ……", target.device_id.0);
    let device = bt.device(target.device_id.clone());
    wait(device.connect())?;
    println!("已连接。");

    if let Some(name) = wait(device.platform_name())? {
        println!("设备名：{name}");
    }

    // Battery level needs the GATT tree discovered first.
    wait(device.discover_services())?;
    match wait(device.read_battery_level()) {
        Ok(level) => println!("电量：{level}%"),
        Err(err) => println!("读取电量失败：{err}"),
    }

    wait(device.disconnect())?;
    println!("已断开连接。");
    Ok(())
}

/// Waits on `future` on this thread.
fn wait<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::park();
    }
}
