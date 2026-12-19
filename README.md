<div align="center">

# Viso Ext

### Extend Viso. Connect to everything.

**More capabilities. Less platform-specific code.**

Build apps that do more than look great. Access native device features, connect to services,
work with local data, and integrate with the operating system through modular Rust extensions
for the [Viso](https://github.com/visoui/viso) ecosystem.

[Website](https://viso.im) · [Viso Framework](https://github.com/visoui/viso) · [Explore Extensions](#explore-the-extensions) · [Get Started](#get-started) · [Contribute](#build-with-us)

[![Stars](https://img.shields.io/github/stars/visoui/viso-ext?style=flat-square&logo=github&color=EAB308)](https://github.com/visoui/viso-ext/stargazers)
[![Forks](https://img.shields.io/github/forks/visoui/viso-ext?style=flat-square&logo=github&color=64748B)](https://github.com/visoui/viso-ext/forks)
[![Watchers](https://img.shields.io/github/watchers/visoui/viso-ext?style=flat-square&logo=github&color=64748B)](https://github.com/visoui/viso-ext/watchers)
[![Contributors](https://img.shields.io/github/contributors/visoui/viso-ext?style=flat-square&color=64748B)](https://github.com/visoui/viso-ext/graphs/contributors)

[![Rust](https://img.shields.io/badge/Built%20with-Rust-0F766E?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Crates.io](https://img.shields.io/badge/Available%20on-crates.io-0F766E?style=flat-square&logo=rust)](#explore-the-extensions)
[![Last commit](https://img.shields.io/github/last-commit/visoui/viso-ext?style=flat-square&color=64748B)](https://github.com/visoui/viso-ext/commits/)
[![License](https://img.shields.io/github/license/visoui/viso-ext?style=flat-square&color=64748B)](#license)

**Native APIs · Device Capabilities · Connectivity · Local Data**

</div>

---

## Give your apps a world beyond the UI

An exceptional app is more than its interface. It takes a photo, remembers a preference,
receives a message, shares a file, or keeps working when the network disappears.

Viso Ext brings those capabilities into the Viso ecosystem through focused, independently
usable crates. Instead of rebuilding the same platform integrations for every project,
choose the extensions your app needs and spend more time on what makes it unique.

## Why Viso Ext?

<table>
<tr>
<td width="50%" valign="top">
<h3>01 · Native where it matters</h3>
<p>Connect to system services through platform backends, from Apple Keychain and Android Camera2 to Windows credential storage and browser APIs.</p>
</td>
<td width="50%" valign="top">
<h3>02 · Modular by design</h3>
<p>Choose the crates your project needs. Add networking, storage, media or system integration without treating every extension as a mandatory dependency.</p>
</td>
</tr>
<tr>
<td valign="top">
<h3>03 · Less platform glue</h3>
<p>Use shared Rust interfaces for common tasks while the extensions handle the differences between operating systems. Keep platform-specific behavior where it belongs.</p>
</td>
<td valign="top">
<h3>04 · Built for interactive apps</h3>
<p>Many services return asynchronous replies, so waiting for the OS, a network request or user input does not have to block the UI.</p>
</td>
</tr>
<tr>
<td valign="top">
<h3>05 · Designed to be tested</h3>
<p>Selected extensions provide mock services or in-memory implementations for testing without a physical device, live network or production database.</p>
</td>
<td valign="top">
<h3>06 · Part of the Viso ecosystem</h3>
<p>Use Rust APIs directly, and explore declarative <code>.vs</code> integrations in crates that expose a DSL feature. Combine native capabilities with Viso's UI and tooling.</p>
</td>
</tr>
</table>

## Explore the extensions

Find a capability, add its crate, and start building. Explore published packages by category,
with live version and total download badges and direct links to their API references.

[Networking & connectivity](#networking--connectivity) · [Real-time communication & notifications](#real-time-communication--notifications) · [Audio, video & capture](#audio-video--capture) · [Device & environment](#device--environment) · [Maps & offline navigation](#maps--offline-navigation) · [Security, identity & data](#security-identity--data) · [System integration & productivity](#system-integration--productivity) · [App lifecycle, commerce & reliability](#app-lifecycle-commerce--reliability) · [Shared infrastructure](#shared-infrastructure)

### Networking & connectivity

Connect to services, inspect network state, and communicate with nearby hardware.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-net`](https://crates.io/crates/viso-net) | HTTP, WebSocket and optional WebTransport; streaming requests and file transfers. | [![Version](https://img.shields.io/crates/v/viso-net?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-net) | [![Downloads](https://img.shields.io/crates/d/viso-net?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-net) | [docs.rs](https://docs.rs/viso-net/latest/) |
| [`viso-connectivity`](https://crates.io/crates/viso-connectivity) | Detect active network transports and subscribe to connectivity changes. | [![Version](https://img.shields.io/crates/v/viso-connectivity?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-connectivity) | [![Downloads](https://img.shields.io/crates/d/viso-connectivity?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-connectivity) | [docs.rs](https://docs.rs/viso-connectivity/latest/) |
| [`viso-network`](https://crates.io/crates/viso-network) | Read Wi-Fi network details, IP addresses, subnet and gateway information. | [![Version](https://img.shields.io/crates/v/viso-network?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-network) | [![Downloads](https://img.shields.io/crates/d/viso-network?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-network) | [docs.rs](https://docs.rs/viso-network/latest/) |
| [`viso-ble`](https://crates.io/crates/viso-ble) | Bluetooth Low Energy central: scan, connect, discover GATT services, read, write and subscribe. | [![Version](https://img.shields.io/crates/v/viso-ble?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-ble) | [![Downloads](https://img.shields.io/crates/d/viso-ble?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-ble) | [docs.rs](https://docs.rs/viso-ble/latest/) |

### Real-time communication & notifications

Build voice, video, messaging and collaborative experiences.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-rtc`](https://crates.io/crates/viso-rtc) | WebRTC peer connections, real-time media and data channels with app-provided signaling. | [![Version](https://img.shields.io/crates/v/viso-rtc?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-rtc) | [![Downloads](https://img.shields.io/crates/d/viso-rtc?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-rtc) | [docs.rs](https://docs.rs/viso-rtc/latest/) |
| [`viso-livekit`](https://crates.io/crates/viso-livekit) | LiveKit rooms, group calls, live streams and participant media tracks. | [![Version](https://img.shields.io/crates/v/viso-livekit?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-livekit) | [![Downloads](https://img.shields.io/crates/d/viso-livekit?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-livekit) | [docs.rs](https://docs.rs/viso-livekit/latest/) |
| [`viso-call`](https://crates.io/crates/viso-call) | Native system call presentation, incoming call handling and call events. | [![Version](https://img.shields.io/crates/v/viso-call?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-call) | [![Downloads](https://img.shields.io/crates/d/viso-call?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-call) | [docs.rs](https://docs.rs/viso-call/latest/) |
| [`viso-push`](https://crates.io/crates/viso-push) | Register for platform push services and receive messages. | [![Version](https://img.shields.io/crates/v/viso-push?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-push) | [![Downloads](https://img.shields.io/crates/d/viso-push?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-push) | [docs.rs](https://docs.rs/viso-push/latest/) |
| [`viso-local-notification`](https://crates.io/crates/viso-local-notification) | Post, update and withdraw local notifications. | [![Version](https://img.shields.io/crates/v/viso-local-notification?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-local-notification) | [![Downloads](https://img.shields.io/crates/d/viso-local-notification?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-local-notification) | [docs.rs](https://docs.rs/viso-local-notification/latest/) |

### Audio, video & capture

Capture, process and stream media from native devices.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-audio`](https://crates.io/crates/viso-audio) | Audio input and output streams, device selection and audio session routing. | [![Version](https://img.shields.io/crates/v/viso-audio?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-audio) | [![Downloads](https://img.shields.io/crates/d/viso-audio?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-audio) | [docs.rs](https://docs.rs/viso-audio/latest/) |
| [`viso-camera`](https://crates.io/crates/viso-camera) | Native camera capture, live previews and frame access. | [![Version](https://img.shields.io/crates/v/viso-camera?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-camera) | [![Downloads](https://img.shields.io/crates/d/viso-camera?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-camera) | [docs.rs](https://docs.rs/viso-camera/latest/) |
| [`viso-screen-capture`](https://crates.io/crates/viso-screen-capture) | Capture a display or window as a stream of frames. | [![Version](https://img.shields.io/crates/v/viso-screen-capture?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-screen-capture) | [![Downloads](https://img.shields.io/crates/d/viso-screen-capture?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-screen-capture) | [docs.rs](https://docs.rs/viso-screen-capture/latest/) |
| [`viso-video`](https://crates.io/crates/viso-video) | Frame-accurate video decoding, file encoding and real-time stream codecs. | [![Version](https://img.shields.io/crates/v/viso-video?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-video) | [![Downloads](https://img.shields.io/crates/d/viso-video?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-video) | [docs.rs](https://docs.rs/viso-video/latest/) |
| [`viso-scanner`](https://crates.io/crates/viso-scanner) | Scan QR codes and barcodes from live camera frames or images. | [![Version](https://img.shields.io/crates/v/viso-scanner?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-scanner) | [![Downloads](https://img.shields.io/crates/d/viso-scanner?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-scanner) | [docs.rs](https://docs.rs/viso-scanner/latest/) |
| [`viso-midi`](https://crates.io/crates/viso-midi) | Discover native MIDI ports and send or receive MIDI messages. | [![Version](https://img.shields.io/crates/v/viso-midi?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-midi) | [![Downloads](https://img.shields.io/crates/d/viso-midi?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-midi) | [docs.rs](https://docs.rs/viso-midi/latest/) |

### Device & environment

Make apps responsive to hardware, location and system state.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-device`](https://crates.io/crates/viso-device) | Read device model, OS version, memory, disk and platform-specific device information. | [![Version](https://img.shields.io/crates/v/viso-device?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-device) | [![Downloads](https://img.shields.io/crates/d/viso-device?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-device) | [docs.rs](https://docs.rs/viso-device/latest/) |
| [`viso-battery`](https://crates.io/crates/viso-battery) | Battery charge, charging state and power-saving mode. | [![Version](https://img.shields.io/crates/v/viso-battery?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-battery) | [![Downloads](https://img.shields.io/crates/d/viso-battery?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-battery) | [docs.rs](https://docs.rs/viso-battery/latest/) |
| [`viso-brightness`](https://crates.io/crates/viso-brightness) | Control supported screen brightness settings and keep the screen awake. | [![Version](https://img.shields.io/crates/v/viso-brightness?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-brightness) | [![Downloads](https://img.shields.io/crates/d/viso-brightness?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-brightness) | [docs.rs](https://docs.rs/viso-brightness/latest/) |
| [`viso-sensors`](https://crates.io/crates/viso-sensors) | Accelerometer, gyroscope, magnetometer, barometer and ambient light readings. | [![Version](https://img.shields.io/crates/v/viso-sensors?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-sensors) | [![Downloads](https://img.shields.io/crates/d/viso-sensors?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-sensors) | [docs.rs](https://docs.rs/viso-sensors/latest/) |
| [`viso-geolocator`](https://crates.io/crates/viso-geolocator) | Current location, location updates and permissions. | [![Version](https://img.shields.io/crates/v/viso-geolocator?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-geolocator) | [![Downloads](https://img.shields.io/crates/d/viso-geolocator?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-geolocator) | [docs.rs](https://docs.rs/viso-geolocator/latest/) |

### Maps & offline navigation

Build location-aware experiences with online and offline map data.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-tiles`](https://crates.io/crates/viso-tiles) | PMTiles, MBTiles and XYZ tile sources, disk caching and offline region downloads. | [![Version](https://img.shields.io/crates/v/viso-tiles?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-tiles) | [![Downloads](https://img.shields.io/crates/d/viso-tiles?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-tiles) | [docs.rs](https://docs.rs/viso-tiles/latest/) |
| [`viso-map-nav`](https://crates.io/crates/viso-map-nav) | Offline place search, route planning, turn-by-turn navigation and elevation profiles. | [![Version](https://img.shields.io/crates/v/viso-map-nav?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-map-nav) | [![Downloads](https://img.shields.io/crates/d/viso-map-nav?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-map-nav) | [docs.rs](https://docs.rs/viso-map-nav/latest/) |
| [`viso-map-build`](https://crates.io/crates/viso-map-build) | Build vector tiles, routing graphs and search indexes from OpenStreetMap data. | [![Version](https://img.shields.io/crates/v/viso-map-build?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-map-build) | [![Downloads](https://img.shields.io/crates/d/viso-map-build?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-map-build) | [docs.rs](https://docs.rs/viso-map-build/latest/) |

### Security, identity & data

Authenticate users and store application data locally.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-auth`](https://crates.io/crates/viso-auth) | Native biometric authentication and supported device credential fallback. | [![Version](https://img.shields.io/crates/v/viso-auth?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-auth) | [![Downloads](https://img.shields.io/crates/d/viso-auth?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-auth) | [docs.rs](https://docs.rs/viso-auth/latest/) |
| [`viso-auth-web`](https://crates.io/crates/viso-auth-web) | OS-managed OAuth and SSO browser authentication sessions (currently iOS). | [![Version](https://img.shields.io/crates/v/viso-auth-web?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-auth-web) | [![Downloads](https://img.shields.io/crates/d/viso-auth-web?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-auth-web) | [docs.rs](https://docs.rs/viso-auth-web/latest/) |
| [`viso-secure-storage`](https://crates.io/crates/viso-secure-storage) | Keep credentials and small secrets in platform credential stores. | [![Version](https://img.shields.io/crates/v/viso-secure-storage?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-secure-storage) | [![Downloads](https://img.shields.io/crates/d/viso-secure-storage?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-secure-storage) | [docs.rs](https://docs.rs/viso-secure-storage/latest/) |
| [`viso-sqlite`](https://crates.io/crates/viso-sqlite) | Local SQLite databases, migrations, queries and transactions. | [![Version](https://img.shields.io/crates/v/viso-sqlite?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-sqlite) | [![Downloads](https://img.shields.io/crates/d/viso-sqlite?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-sqlite) | [docs.rs](https://docs.rs/viso-sqlite/latest/) |
| [`viso-dir`](https://crates.io/crates/viso-dir) | Find platform-specific configuration, data, cache and user directories. | [![Version](https://img.shields.io/crates/v/viso-dir?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-dir) | [![Downloads](https://img.shields.io/crates/d/viso-dir?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-dir) | [docs.rs](https://docs.rs/viso-dir/latest/) |

### System integration & productivity

Fit naturally into the operating system and its user workflows.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-file-picker`](https://crates.io/crates/viso-file-picker) | Native file dialogs and media selection. | [![Version](https://img.shields.io/crates/v/viso-file-picker?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-file-picker) | [![Downloads](https://img.shields.io/crates/d/viso-file-picker?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-file-picker) | [docs.rs](https://docs.rs/viso-file-picker/latest/) |
| [`viso-share`](https://crates.io/crates/viso-share) | Share text, links and supported attachments through system interfaces. | [![Version](https://img.shields.io/crates/v/viso-share?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-share) | [![Downloads](https://img.shields.io/crates/d/viso-share?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-share) | [docs.rs](https://docs.rs/viso-share/latest/) |
| [`viso-open`](https://crates.io/crates/viso-open) | Open URLs and other supported URI schemes using platform handlers. | [![Version](https://img.shields.io/crates/v/viso-open?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-open) | [![Downloads](https://img.shields.io/crates/d/viso-open?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-open) | [docs.rs](https://docs.rs/viso-open/latest/) |
| [`viso-print`](https://crates.io/crates/viso-print) | Print PDF documents through native system print interfaces. | [![Version](https://img.shields.io/crates/v/viso-print?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-print) | [![Downloads](https://img.shields.io/crates/d/viso-print?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-print) | [docs.rs](https://docs.rs/viso-print/latest/) |
| [`viso-calendar`](https://crates.io/crates/viso-calendar) | Read and manage calendar events and supported reminders. | [![Version](https://img.shields.io/crates/v/viso-calendar?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-calendar) | [![Downloads](https://img.shields.io/crates/d/viso-calendar?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-calendar) | [docs.rs](https://docs.rs/viso-calendar/latest/) |
| [`viso-home-widget`](https://crates.io/crates/viso-home-widget) | Home-screen widgets and supported Live Activities. | [![Version](https://img.shields.io/crates/v/viso-home-widget?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-home-widget) | [![Downloads](https://img.shields.io/crates/d/viso-home-widget?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-home-widget) | [docs.rs](https://docs.rs/viso-home-widget/latest/) |
| [`viso-hotkey`](https://crates.io/crates/viso-hotkey) | Register global keyboard shortcuts on supported desktop systems. | [![Version](https://img.shields.io/crates/v/viso-hotkey?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-hotkey) | [![Downloads](https://img.shields.io/crates/d/viso-hotkey?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-hotkey) | [docs.rs](https://docs.rs/viso-hotkey/latest/) |
| [`viso-pty`](https://crates.io/crates/viso-pty) | Spawn and control child processes through native pseudo-terminals. | [![Version](https://img.shields.io/crates/v/viso-pty?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-pty) | [![Downloads](https://img.shields.io/crates/d/viso-pty?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-pty) | [docs.rs](https://docs.rs/viso-pty/latest/) |

### App lifecycle, commerce & reliability

Ship, maintain and monetize applications.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-background`](https://crates.io/crates/viso-background) | Schedule background work through supported operating-system schedulers. | [![Version](https://img.shields.io/crates/v/viso-background?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-background) | [![Downloads](https://img.shields.io/crates/d/viso-background?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-background) | [docs.rs](https://docs.rs/viso-background/latest/) |
| [`viso-iap`](https://crates.io/crates/viso-iap) | In-app purchases, product catalogs, restoration and subscription status. | [![Version](https://img.shields.io/crates/v/viso-iap?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-iap) | [![Downloads](https://img.shields.io/crates/d/viso-iap?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-iap) | [docs.rs](https://docs.rs/viso-iap/latest/) |
| [`viso-crash`](https://crates.io/crates/viso-crash) | Capture panic and crash reports, with next-launch delivery to a chosen server. | [![Version](https://img.shields.io/crates/v/viso-crash?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-crash) | [![Downloads](https://img.shields.io/crates/d/viso-crash?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-crash) | [docs.rs](https://docs.rs/viso-crash/latest/) |
| [`viso-updater`](https://crates.io/crates/viso-updater) | Check for, verify and install signed desktop application updates. | [![Version](https://img.shields.io/crates/v/viso-updater?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-updater) | [![Downloads](https://img.shields.io/crates/d/viso-updater?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-updater) | [docs.rs](https://docs.rs/viso-updater/latest/) |

### Shared infrastructure

Foundational crates used by extension authors and platform integrations.

| Extension | What it unlocks | Version | Downloads | API |
| --- | --- | --- | --- | --- |
| [`viso-common`](https://crates.io/crates/viso-common) | Shared reply, permission, file location and service error types. | [![Version](https://img.shields.io/crates/v/viso-common?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-common) | [![Downloads](https://img.shields.io/crates/d/viso-common?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-common) | [docs.rs](https://docs.rs/viso-common/latest/) |
| [`viso-android-env`](https://crates.io/crates/viso-android-env) | Access the Android activity and Java VM/JNI context from Rust. | [![Version](https://img.shields.io/crates/v/viso-android-env?style=flat-square&label=%20&color=0F766E)](https://crates.io/crates/viso-android-env) | [![Downloads](https://img.shields.io/crates/d/viso-android-env?style=flat-square&label=%20&color=64748B)](https://crates.io/crates/viso-android-env) | [docs.rs](https://docs.rs/viso-android-env/latest/) |

> Browse the [source repository](https://github.com/visoui/viso-ext) for workspace members and unpublished changes. Platform support, permissions and feature flags vary by crate; check the linked API documentation before integrating.

## Built for the platforms your users love

<div align="center">

![macOS](https://img.shields.io/badge/macOS-111827?style=flat-square&logo=apple&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-2563EB?style=flat-square)
![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)
![iOS](https://img.shields.io/badge/iOS-111827?style=flat-square&logo=apple&logoColor=white)
![Android](https://img.shields.io/badge/Android-34A853?style=flat-square&logo=android&logoColor=white)
![Web](https://img.shields.io/badge/Web-0F766E?style=flat-square&logo=webassembly&logoColor=white)

</div>

Extensions target different combinations of desktop, mobile, browser and, in some cases,
BSD platforms. Check each crate's documentation for its support matrix, OS requirements,
permissions and fallbacks. Cross-platform APIs do not imply identical behavior everywhere.

## Get started

Add only what you need to your Rust project:

```bash
cargo add viso-net
cargo add viso-secure-storage
cargo add viso-share
```

### Connect to an API

Use a reusable network client in your application's async code:

```rust
use std::time::Duration;

let client = viso_net::Client::builder()
    .base_url("https://api.example.com")
    .timeout(Duration::from_secs(15))
    .build();

let response = client.get("/status").send().await?;
```

See [`viso-net`](https://docs.rs/viso-net/latest/) for response decoding, interceptors,
WebSocket sessions and optional WebTransport support.

### Share something with the world

Invoke the system sharing interface from a user action:

```rust
use viso_share::ShareSheet;

ShareSheet::new()
    .set_title("Discover Viso")
    .add_text("Built with Viso Ext")
    .add_url("https://viso.im/")
    .share()?;
```

See [`viso-share`](https://docs.rs/viso-share/latest/) for platform-specific sharing behavior.

### Keep secrets in the right place

Use the platform credential store rather than putting credentials in ordinary preferences:

```rust
use viso_secure_storage::SecureStorage;

let storage = SecureStorage::new("com.example.app");
storage.set("session_token", token.as_bytes()).await?;
let saved = storage.get("session_token").await?;
```

See [`viso-secure-storage`](https://docs.rs/viso-secure-storage/latest/) for available backends.
The snippets are integration fragments; use them inside an appropriate function and handle errors
and unavailable platform features in your app.

> [!IMPORTANT]
> Some extensions require user consent, platform entitlements, permissions declared in `Viso.toml`, or additional system dependencies. Follow the specific crate's instructions before packaging your app.

## One ecosystem, two complementary layers

| [Viso](https://github.com/visoui/viso) | [Viso Ext](https://github.com/visoui/viso-ext) |
| --- | --- |
| Build interfaces and interactive experiences | Add device, system and service capabilities |
| UI, rendering, declarative language and tooling | Networking, storage, media and OS integrations |
| The foundation of your application | The extensions that connect it to the world |

Together, they give you a foundation for building an experience and the tools to make it useful beyond the screen.

## What will you build?

A photo journal with native media picking and local data. A real-time dashboard with streaming updates.
A communication app with camera, audio, notifications and system call integration. Or an offline-first
workspace that keeps credentials in the system's secure store.

Combine the capabilities your idea calls for. Start small, then extend as your application grows.

## Build with us

Viso Ext grows through the ideas, use cases and platform experience of its developers.

- **Request a capability:** tell us which system integration your app needs and which platforms matter.
- **Report a bug:** include the crate, version, OS, reproduction steps and expected behavior.
- **Contribute code:** improve an existing backend, add tests or propose a new extension.
- **Share what you build:** show the community how you use Viso and its extensions.

[Open an issue](https://github.com/visoui/viso-ext/issues) · [Explore pull requests](https://github.com/visoui/viso-ext/pulls) · [Browse contributors](https://github.com/visoui/viso-ext/graphs/contributors)

## License

Published extensions such as `viso-net` and `viso-call` are available under MIT or Apache-2.0.
Refer to each crate's license and any third-party notices for the terms that apply to that crate.

---

<div align="center">

**Build with Viso. Go further with Viso Ext.**

If these extensions help you build something great, give the project a star and follow its development.

[![Star Viso Ext](https://img.shields.io/badge/Star-Viso%20Ext-EAB308?style=for-the-badge&logo=github&logoColor=white)](https://github.com/visoui/viso-ext/stargazers)
[![Explore Viso](https://img.shields.io/badge/Explore-Viso-0F766E?style=for-the-badge&logo=github&logoColor=white)](https://github.com/visoui/viso)

[viso.im](https://viso.im)

</div>
