// The browser half of the crate's calls: an `RTCPeerConnection`, its
// channels and its tracks, each wrapped so that the Rust half reaches it
// by a few calls and hears of it through one function, `tell(kind, value)`.
// Nothing here tells synchronously inside a call from Rust.

/** How fast a level falls once the sound does, per 10 ms. */
const RELEASE = 0.85;
/** A channel's unsent bytes it is told of room below. */
const ROOM = 256 * 1024;

let audio;
/** The page's `AudioContext`, made once, resumed whenever it may be. */
function context() {
  audio ??= new AudioContext({ latencyHint: "interactive" });
  if (audio.state === "suspended") audio.resume().catch(() => {});
  return audio;
}

/** A meter's level: `peak` at once, falling slowly after. */
function meter(m, peak) {
  const now = performance.now();
  m.shown = Math.max(peak, (m.shown ?? 0) * Math.pow(RELEASE, (now - (m.at ?? now)) / 10));
  m.at = now;
  return m.shown;
}

/** The stream and track ids of an `msid` value; a stream of `-` is none. */
function ids(text) {
  const [stream = "", track = ""] = text.trim().split(/\s+/);
  return [stream === "-" ? "" : stream, track];
}

/**
 * The stream and track the section `mid` of `sdp` names: its `a=msid`,
 * else an `a=ssrc` line's `msid:`, as an SFU may write it.
 */
function msid(sdp, mid) {
  for (const section of sdp.split(/\r?\nm=/).slice(1)) {
    const lines = section.split(/\r?\n/);
    if (!lines.includes("a=mid:" + mid)) continue;
    const line = lines.find((l) => l.startsWith("a=msid:"));
    if (line) return ids(line.slice(7));
    const ssrc = lines.find((l) => /^a=ssrc:\d+ msid:/.test(l));
    if (ssrc) return ids(ssrc.slice(ssrc.indexOf("msid:") + 5));
    break;
  }
  return ["", ""];
}

/** The codecs pictures may go in, by the names the Rust half gives them. */
const NAMED = { "video/av1": "av1", "video/h265": "h265", "video/h264": "h264", "video/vp8": "vp8" };

/**
 * Orders the codecs `transceiver` offers or answers as `order` names them
 * (`av1`, `h265`, `h264`, `vp8`), the better first, of those the browser decodes:
 * a sender takes the first of the other side's it can send. H.264's
 * Constrained Baseline in packetization mode 1 leads its own; a named codec
 * left out of `order` is left out; the rest follow in the browser's order.
 */
function preferCodecs(transceiver, order) {
  if (!transceiver?.setCodecPreferences || !globalThis.RTCRtpReceiver?.getCapabilities) return;
  const codecs = RTCRtpReceiver.getCapabilities("video")?.codecs ?? [];
  const rank = (codec) => {
    const name = NAMED[codec.mimeType.toLowerCase()];
    if (!name) return order.length * 2;
    const at = order.indexOf(name);
    if (at < 0) return -1;
    const fmtp = codec.sdpFmtpLine ?? "";
    const baseline = fmtp.includes("packetization-mode=1") && fmtp.includes("profile-level-id=42e01f");
    return at * 2 + (name === "h264" && !baseline ? 1 : 0);
  };
  const kept = codecs.filter((c) => rank(c) >= 0).sort((a, b) => rank(a) - rank(b));
  try {
    transceiver.setCodecPreferences(kept);
  } catch {}
}

/** Whether the browser sends pictures in `name` (`av1`, `h265`, `h264`, `vp8`). */
export function sends(name) {
  const codecs = globalThis.RTCRtpSender?.getCapabilities?.("video")?.codecs ?? [];
  return codecs.some((c) => NAMED[c.mimeType.toLowerCase()] === name);
}

/** What failed, as the Rust half reads it: `kind:why`. */
function failure(kind, e) {
  if (typeof e === "string") return e;
  return kind + ":" + (e?.message ?? String(e));
}

/** The value of `now - last` for the counter `key` of two reports. */
function delta(now, last, key) {
  return Math.max(0, (now?.[key] ?? 0) - (last?.[key] ?? 0));
}

export class RtcPeer {
  constructor(servers, relay, bitrate, codecs, tell) {
    const pc = new RTCPeerConnection({
      iceServers: servers,
      iceTransportPolicy: relay ? "relay" : "all",
      bundlePolicy: "max-bundle",
      rtcpMuxPolicy: "require",
    });
    this.pc = pc;
    this.bitrate = bitrate;
    this.codecs = codecs;
    this.say = (kind, value) => {
      if (!this.closed) tell(kind, value);
    };
    // The stream this side's tracks are in.
    this.stream = new MediaStream();
    // Candidates come before the description they go with.
    this.held = [];
    // Whether a description was made or taken: what is asked for before
    // goes in the first.
    this.began = false;
    this.channels = 0;
    this.remotes = new Map();
    this.locals = new Set();
    this.closed = false;
    pc.onicecandidate = (e) => {
      if (!e.candidate) this.say("done");
      else if (e.candidate.candidate) this.say("candidate", e.candidate.candidate);
    };
    pc.onconnectionstatechange = () => this.say("state", pc.connectionState);
    pc.ondatachannel = (e) => {
      this.channels++;
      this.say("channel", e.channel);
    };
    pc.ontrack = (e) => this.heard(e.transceiver, e.track, e.receiver);
    pc.onnegotiationneeded = () => {
      if (this.began) this.say("negotiate");
    };
    this.timer = setInterval(() => this.report(), 1000);
  }

  async offer() {
    if (this.closed) throw "closed";
    if (!this.pc.getTransceivers().length && !this.channels) throw "nothing";
    this.began = true;
    this.prefer();
    try {
      await this.pc.setLocalDescription();
    } catch (e) {
      throw failure("rtc", e);
    }
    this.watch();
    return this.pc.localDescription.sdp;
  }

  /** Orders the codecs of every section of pictures as its track or the call asks. */
  prefer() {
    const orders = new Map();
    for (const l of this.locals) if (l.order) orders.set(l.sender, l.order);
    for (const t of this.pc.getTransceivers()) {
      if (!t.stopped && t.receiver.track?.kind === "video") {
        preferCodecs(t, orders.get(t.sender) ?? this.codecs);
      }
    }
  }

  async answer(sdp) {
    if (this.closed) throw "closed";
    this.began = true;
    try {
      await this.pc.setRemoteDescription({ type: "offer", sdp });
    } catch (e) {
      throw failure("description", e);
    }
    this.release();
    this.prefer();
    try {
      await this.pc.setLocalDescription();
    } catch (e) {
      throw failure("rtc", e);
    }
    this.settle();
    return this.pc.localDescription.sdp;
  }

  async accepted(sdp) {
    if (this.closed) throw "closed";
    if (this.pc.signalingState !== "have-local-offer") throw "nooffer";
    try {
      await this.pc.setRemoteDescription({ type: "answer", sdp });
    } catch (e) {
      throw failure("description", e);
    }
    this.release();
    this.settle();
  }

  /** Withdraws the offer in flight, asking for the next. */
  withdraw() {
    if (this.closed || this.pc.signalingState !== "have-local-offer") return;
    this.pc.setLocalDescription({ type: "rollback" }).then(
      () => this.say("negotiate"),
      () => {},
    );
  }

  candidate(line) {
    if (this.closed) return;
    const init = { candidate: line, sdpMLineIndex: 0 };
    if (!this.pc.remoteDescription) this.held.push(init);
    else this.pc.addIceCandidate(init).catch(() => {});
  }

  /** The candidates held for the description that came. */
  release() {
    for (const init of this.held.splice(0)) this.pc.addIceCandidate(init).catch(() => {});
  }

  restart() {
    if (!this.closed) this.pc.restartIce();
  }

  channel(label, ordered, unreliable) {
    this.channels++;
    return this.pc.createDataChannel(
      label,
      unreliable ? { ordered: false, maxRetransmits: 0 } : { ordered },
    );
  }

  audio(microphone) {
    const track = new RtcLocalAudio(this, microphone);
    this.locals.add(track);
    return track;
  }

  /**
   * A track of pictures, in `codecs` of the call's (the call's own where
   * none), carrying `of`'s pictures where it is given.
   */
  video(screen, codecs, of) {
    const order = codecs.length ? codecs.filter((c) => this.codecs.includes(c)) : null;
    const track = new RtcLocalVideo(this, screen, order, of ?? null);
    this.locals.add(track);
    return track;
  }

  /** A track the other side sends, on `transceiver`, in place of the one before. */
  heard(transceiver, track, receiver) {
    this.remotes.get(transceiver)?.end();
    const [stream, id] = msid(this.pc.remoteDescription?.sdp ?? "", transceiver.mid);
    const Remote = track.kind === "audio" ? RtcRemoteAudio : RtcRemoteVideo;
    const remote = new Remote(track, receiver, stream, id);
    this.remotes.set(transceiver, remote);
    this.say(track.kind, remote);
  }

  /**
   * After a description of the other side's: the tracks it sends no more
   * end, one it names anew is told as new, and the sound's rate is capped.
   */
  settle() {
    const sdp = this.pc.remoteDescription?.sdp ?? "";
    for (const [transceiver, remote] of this.remotes) {
      if (remote.ended) continue;
      if (transceiver.stopped || !(transceiver.currentDirection ?? "").includes("recv")) {
        remote.end();
        continue;
      }
      const [stream, id] = msid(sdp, transceiver.mid);
      if (stream !== remote.streamId || id !== remote.trackId) {
        this.heard(transceiver, remote.track, remote.receiver);
      }
    }
    for (const sender of this.pc.getSenders()) {
      if (!this.isAudio(sender)) continue;
      const parameters = sender.getParameters();
      const encoding = parameters.encodings?.[0];
      if (!encoding || encoding.maxBitrate === this.bitrate) continue;
      encoding.maxBitrate = this.bitrate;
      sender.setParameters(parameters).catch(() => {});
    }
    for (const t of this.locals) t.hold?.();
    this.watch();
  }

  isAudio(sender) {
    for (const t of this.locals) if (t.sender === sender) return t instanceof RtcLocalAudio;
    return false;
  }

  /** Hears of the other side closing the call: the DTLS transport closed. */
  watch() {
    const transport =
      this.pc.sctp?.transport ??
      this.pc.getSenders().find((s) => s.transport)?.transport ??
      this.pc.getReceivers().find((r) => r.transport)?.transport;
    if (!transport || transport === this.dtls) return;
    this.dtls = transport;
    transport.addEventListener("statechange", () => {
      if (transport.state === "closed" && !this.closed) {
        this.say("state", "closed");
        this.close();
      }
    });
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    clearInterval(this.timer);
    for (const track of this.locals) track.halt();
    for (const remote of this.remotes.values()) remote.end();
    this.pc.close();
  }

  /** The call's stats each second, and its tracks'. */
  async report() {
    let report;
    try {
      report = await this.pc.getStats();
    } catch {
      return;
    }
    if (this.closed) return;
    const now = performance.now();
    const last = this.last;
    const dt = last ? (now - last.at) / 1000 : 0;
    const stats = {
      rtt: null,
      sentLoss: null,
      receivedLoss: null,
      jitter: null,
      sendBitrate: 0,
      receiveBitrate: 0,
      audioBitrate: 0,
      audioDelay: null,
      path: null,
      codecs: [],
    };
    let pair = null;
    report.forEach((s) => {
      if (s.type === "transport" && s.selectedCandidatePairId) pair ??= report.get(s.selectedCandidatePairId);
    });
    report.forEach((s) => {
      if (!pair && s.type === "candidate-pair" && s.nominated && s.state === "succeeded") pair = s;
    });
    const sample = { at: now, pair, inbound: new Map() };
    if (pair) {
      if (pair.currentRoundTripTime != null) stats.rtt = pair.currentRoundTripTime;
      if (dt > 0 && last.pair) {
        stats.sendBitrate = (delta(pair, last.pair, "bytesSent") * 8) / dt;
        stats.receiveBitrate = (delta(pair, last.pair, "bytesReceived") * 8) / dt;
      }
      const local = report.get(pair.localCandidateId);
      const remote = report.get(pair.remoteCandidateId);
      if (local && remote) {
        stats.path = {
          local: local.address ?? local.ip ?? "",
          localPort: local.port ?? 0,
          localKind: local.candidateType ?? "",
          remote: remote.address ?? remote.ip ?? "",
          remotePort: remote.port ?? 0,
          remoteKind: remote.candidateType ?? "",
          tcp: local.protocol === "tcp" || (local.relayProtocol ?? "udp") !== "udp",
        };
      }
    }
    const codecs = new Set();
    let lost = 0;
    let received = 0;
    let delay = 0;
    let emitted = 0;
    const outbound = new Map();
    report.forEach((s) => {
      if (s.type === "inbound-rtp") {
        const before = last?.inbound.get(s.id);
        lost += delta(s, before, "packetsLost");
        received += delta(s, before, "packetsReceived");
        sample.inbound.set(s.id, s);
        if (s.codecId) codecs.add(report.get(s.codecId)?.mimeType?.toLowerCase());
        if (s.kind === "audio") {
          if (s.jitter != null) stats.jitter = Math.max(stats.jitter ?? 0, s.jitter);
          delay += delta(s, before, "jitterBufferDelay");
          emitted += delta(s, before, "jitterBufferEmittedCount");
        }
        for (const remote of this.remotes.values()) {
          if (remote.track.id === s.trackIdentifier) remote.counted(s, before);
        }
      } else if (s.type === "outbound-rtp") {
        if (s.codecId) codecs.add(report.get(s.codecId)?.mimeType?.toLowerCase());
        if (s.kind === "audio") stats.audioBitrate = Math.max(stats.audioBitrate, s.targetBitrate ?? 0);
        const source = report.get(s.mediaSourceId);
        if (source?.trackIdentifier) outbound.set(source.trackIdentifier, [s, source]);
      } else if (s.type === "remote-inbound-rtp" && s.fractionLost != null) {
        stats.sentLoss = Math.max(stats.sentLoss ?? 0, s.fractionLost);
      }
    });
    if (last && lost + received > 0) stats.receivedLoss = lost / (lost + received);
    if (emitted > 0) stats.audioDelay = delay / emitted;
    stats.codecs = [...codecs].filter(Boolean);
    for (const track of this.locals) {
      const sent = outbound.get(track.sender.track?.id);
      if (sent) track.counted(...sent);
    }
    this.last = sample;
    this.say("stats", stats);
  }
}

export class RtcLocalAudio {
  constructor(peer, microphone) {
    const ctx = context();
    this.peer = peer;
    // The track the call sends from the first: the samples' own, or the
    // microphone's placeholder until the browser lets it open.
    this.out = ctx.createMediaStreamDestination();
    this.track = this.out.stream.getAudioTracks()[0];
    this.id = this.track.id;
    this.sender = peer.pc.addTrack(this.track, peer.stream);
    this.analyser = ctx.createAnalyser();
    this.analyser.fftSize = 1024;
    this.samples = new Float32Array(this.analyser.fftSize);
    this.isMuted = false;
    this.stopped = false;
    if (microphone) {
      const constraints = {
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      };
      navigator.mediaDevices
        .getUserMedia(constraints)
        .then((stream) => {
          const mic = stream.getAudioTracks()[0];
          if (this.stopped) {
            mic.stop();
            return;
          }
          mic.enabled = !this.isMuted;
          this.mic = mic;
          context().createMediaStreamSource(stream).connect(this.analyser);
          return this.sender.replaceTrack(mic);
        })
        .catch((e) => console.warn("viso-rtc: the microphone did not open:", e));
    } else {
      this.gain = ctx.createGain();
      this.gain.connect(this.out);
      this.gain.connect(this.analyser);
      this.next = 0;
    }
  }

  push(samples, rate) {
    if (!this.gain || this.stopped || !samples.length) return;
    const ctx = context();
    const buffer = ctx.createBuffer(1, samples.length, rate);
    buffer.copyToChannel(samples, 0);
    const source = ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(this.gain);
    // Each block right after the one before, a little ahead of the clock.
    const now = ctx.currentTime;
    if (this.next < now + 0.005 || this.next > now + 0.3) this.next = now + 0.04;
    source.start(this.next);
    this.next += buffer.duration;
  }

  setMuted(muted) {
    this.isMuted = muted;
    if (this.mic) this.mic.enabled = !muted;
    if (this.gain) this.gain.gain.value = muted ? 0 : 1;
  }

  muted() {
    return this.isMuted;
  }

  level() {
    this.analyser.getFloatTimeDomainData(this.samples);
    let peak = 0;
    for (const x of this.samples) peak = Math.max(peak, Math.abs(x));
    const level = meter(this, this.isMuted || this.stopped ? 0 : Math.min(peak, 1));
    return this.isMuted ? 0 : level;
  }

  counted() {}

  stop() {
    if (this.stopped) return;
    this.halt();
    this.peer.locals.delete(this);
    if (!this.peer.closed) {
      try {
        this.peer.pc.removeTrack(this.sender);
      } catch {}
    }
  }

  halt() {
    this.stopped = true;
    this.mic?.stop();
    this.track.stop();
    this.gain?.disconnect();
  }
}

export class RtcRemoteAudio {
  constructor(track, receiver, stream, id) {
    this.track = track;
    this.receiver = receiver;
    this.streamId = stream;
    this.trackId = id;
    this.ended = false;
    this.stats = {};
    this.element = new Audio();
    this.element.autoplay = true;
    this.element.srcObject = new MediaStream([track]);
    this.element.play().catch(() => {});
  }

  setMuted(muted) {
    this.element.muted = muted;
  }

  muted() {
    return this.element.muted;
  }

  setVolume(volume) {
    this.element.volume = Math.min(1, Math.max(0, volume));
  }

  level() {
    if (this.ended) return meter(this, 0);
    // The loudest of the sound decoded in the last moment, and of the
    // levels its packets carry, where the sender wrote them.
    let peak = 0;
    this.analyser ??= this.listen();
    if (this.analyser) {
      this.samples ??= new Float32Array(this.analyser.fftSize);
      this.analyser.getFloatTimeDomainData(this.samples);
      for (const x of this.samples) peak = Math.max(peak, Math.abs(x));
    }
    const now = performance.timeOrigin + performance.now();
    for (const s of this.receiver.getSynchronizationSources()) {
      if (now - s.timestamp < 500) peak = Math.max(peak, s.audioLevel ?? 0);
    }
    return meter(this, Math.min(1, peak));
  }

  /** An analyser of the decoded sound, made the first time it is asked. */
  listen() {
    try {
      const ctx = context();
      this.source = ctx.createMediaStreamSource(new MediaStream([this.track]));
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 2048;
      this.source.connect(analyser);
      return analyser;
    } catch {
      return null;
    }
  }

  counted(s, before) {
    const emitted = delta(s, before, "jitterBufferEmittedCount");
    const frame = 960;
    this.stats = {
      decoded: Math.round(Math.max(0, (s.totalSamplesReceived ?? 0) - (s.concealedSamples ?? 0)) / frame),
      concealed: Math.round((s.concealedSamples ?? 0) / frame),
      recovered: Math.max(0, (s.fecPacketsReceived ?? 0) - (s.fecPacketsDiscarded ?? 0)),
      late: s.packetsDiscarded ?? 0,
      targetDelay: emitted ? (delta(s, before, "jitterBufferTargetDelay") / emitted) * 1000 : this.stats.targetDelay ?? 0,
      delay: emitted ? (delta(s, before, "jitterBufferDelay") / emitted) * 1000 : this.stats.delay ?? 0,
    };
  }

  end() {
    if (this.ended) return;
    this.ended = true;
    this.source?.disconnect();
    this.element.pause();
    this.element.srcObject = null;
  }
}

export class RtcLocalVideo {
  constructor(peer, screen, order, of) {
    this.peer = peer;
    this.order = order;
    // The track whose pictures it carries, coded again, and those that
    // carry its own.
    this.of = of;
    this.copies = new Set();
    if (of) {
      this.track = of.track.clone();
    } else {
      // The pictures the app pushes, drawn into a canvas the call sends.
      this.canvas = document.createElement("canvas");
      this.canvas.width = 16;
      this.canvas.height = 16;
      this.paint = this.canvas.getContext("2d");
      this.track = this.canvas.captureStream().getVideoTracks()[0];
      this.track.contentHint = screen ? "detail" : "motion";
    }
    this.id = this.track.id;
    this.sender = peer.pc.addTrack(this.track, peer.stream);
    this.isMuted = false;
    this.paused = false;
    this.stopped = false;
    this.cameras = 0;
    this.camera = null;
    // The copy of `of`'s camera it sends, while `of` sends one.
    this.followed = null;
    this.stats = {};
    if (of) {
      of.copies.add(this);
      this.follow(of.camera?.track ?? null);
      this.enable();
    }
  }

  /** Sends a copy of `camera`, or its own pictures where none. */
  follow(camera) {
    if (this.stopped) return;
    this.followed?.stop();
    this.followed = camera?.clone() ?? null;
    this.enable();
    this.sender.replaceTrack(this.followed ?? this.track).catch(() => {});
  }

  /** Sends while neither it nor the track it copies is muted. */
  enable() {
    const on = !this.isMuted && !this.of?.isMuted;
    this.track.enabled = on;
    if (this.followed) this.followed.enabled = on;
  }

  push(width, height, rgba) {
    if (this.stopped || this.camera || this.of) return;
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
    }
    this.paint.putImageData(new ImageData(new Uint8ClampedArray(rgba), width, height), 0, 0);
  }

  /** Sends the browser's camera in place of the pushed pictures, until `stopCamera`. */
  sendCamera() {
    if (this.of) return 0;
    const n = ++this.cameras;
    this.camera = { n, track: null };
    const camera = this.camera;
    const constraints = {
      video: { width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 30 } },
    };
    navigator.mediaDevices
      .getUserMedia(constraints)
      .then((stream) => {
        const track = stream.getVideoTracks()[0];
        if (this.camera !== camera || this.stopped) {
          track.stop();
          return;
        }
        track.contentHint = this.track.contentHint;
        track.enabled = !this.isMuted;
        camera.track = track;
        for (const copy of this.copies) copy.follow(track);
        return this.sender.replaceTrack(track);
      })
      .catch((e) => console.warn("viso-rtc: the camera did not open:", e));
    return n;
  }

  stopCamera(n) {
    if (this.camera?.n !== n) return;
    this.camera.track?.stop();
    this.camera = null;
    for (const copy of this.copies) copy.follow(null);
    if (!this.stopped) this.sender.replaceTrack(this.track).catch(() => {});
  }

  setMuted(muted) {
    this.isMuted = muted;
    this.enable();
    if (this.camera?.track) this.camera.track.enabled = !muted;
    for (const copy of this.copies) copy.enable();
  }

  setPaused(paused) {
    this.paused = paused;
    this.hold();
  }

  /** Holds its encodings back while it is paused, lets them go else. */
  hold() {
    if (this.stopped || this.peer.closed) return;
    const parameters = this.sender.getParameters();
    const encodings = parameters.encodings ?? [];
    if (!encodings.length || encodings.every((e) => e.active === !this.paused)) return;
    for (const e of encodings) e.active = !this.paused;
    this.sender.setParameters(parameters).catch(() => {});
  }

  muted() {
    return this.isMuted;
  }

  counted(s, source) {
    this.stats = {
      frames: s.framesSent ?? 0,
      dropped: Math.max(0, (source.frames ?? 0) - (s.framesEncoded ?? 0)),
      keyframesAsked: (s.pliCount ?? 0) + (s.firCount ?? 0),
      width: s.frameWidth ?? 0,
      height: s.frameHeight ?? 0,
      frameRate: s.framesPerSecond ?? 0,
      bitrate: s.targetBitrate ?? 0,
    };
  }

  stop() {
    if (this.stopped) return;
    this.halt();
    this.peer.locals.delete(this);
    if (!this.peer.closed) {
      try {
        this.peer.pc.removeTrack(this.sender);
      } catch {}
    }
  }

  halt() {
    this.stopped = true;
    this.camera?.track?.stop();
    this.camera = null;
    this.followed?.stop();
    this.followed = null;
    this.of?.copies.delete(this);
    this.track.stop();
  }
}

/** Where an element shows a track off the page's view. */
const HIDDEN =
  "position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none;z-index:-1";

export class RtcRemoteVideo {
  constructor(track, receiver, stream, id) {
    this.track = track;
    this.receiver = receiver;
    this.streamId = stream;
    this.trackId = id;
    this.ended = false;
    this.stats = {};
    this.presented = 0;
    this.handed = -1;
    this.time = 0;
  }

  /** The element that plays it for its pictures, made the first time. */
  element() {
    if (this.video) return this.video;
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.autoplay = true;
    video.setAttribute("style", HIDDEN);
    video.srcObject = new MediaStream([this.track]);
    document.body.appendChild(video);
    video.play().catch(() => {});
    if (video.requestVideoFrameCallback) {
      const count = (_, meta) => {
        this.presented = meta.presentedFrames;
        this.time = meta.mediaTime;
        if (!this.ended) video.requestVideoFrameCallback(count);
      };
      video.requestVideoFrameCallback(count);
    }
    this.video = video;
    return video;
  }

  size() {
    const video = this.element();
    if (video.videoWidth) return [video.videoWidth, video.videoHeight];
    if (this.stats.width) return [this.stats.width, this.stats.height];
    return null;
  }

  /** The picture shown now, read back, where it is not the one handed last. */
  frame() {
    const video = this.element();
    const width = video.videoWidth;
    const height = video.videoHeight;
    if (this.ended || !width || !height || video.readyState < 2) return null;
    const presented = video.requestVideoFrameCallback ? this.presented : video.currentTime;
    if (presented === this.handed) return null;
    this.handed = presented;
    this.canvas ??= document.createElement("canvas");
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
      this.paint = null;
    }
    this.paint ??= this.canvas.getContext("2d", { willReadFrequently: true });
    this.paint.drawImage(video, 0, 0, width, height);
    const data = this.paint.getImageData(0, 0, width, height).data;
    return { width, height, data: new Uint8Array(data.buffer), time: this.time || video.currentTime };
  }

  /** A stream of its own, for a view: pausing the view stops this one alone. */
  stream() {
    return new MediaStream([this.track.clone()]);
  }

  counted(s) {
    this.stats = {
      frames: s.framesDecoded ?? 0,
      dropped: (s.framesDropped ?? 0) + Math.max(0, (s.framesReceived ?? 0) - (s.framesDecoded ?? 0) - (s.framesDropped ?? 0)),
      keyframesAsked: (s.pliCount ?? 0) + (s.firCount ?? 0),
      width: s.frameWidth ?? 0,
      height: s.frameHeight ?? 0,
      frameRate: s.framesPerSecond ?? 0,
      bitrate: 0,
    };
  }

  end() {
    if (this.ended) return;
    this.ended = true;
    if (this.video) {
      this.video.pause();
      this.video.srcObject = null;
      this.video.remove();
    }
  }
}

/** Has `channel` tell what comes of it. */
export function watchChannel(channel, tell) {
  channel.binaryType = "arraybuffer";
  channel.bufferedAmountLowThreshold = ROOM;
  channel.onopen = () => tell("open");
  channel.onmessage = (m) => tell("message", m.data);
  channel.onclose = () => tell("close");
  channel.onbufferedamountlow = () => tell("room");
}

/** Has `channel` tell nothing more. */
export function unwatchChannel(channel) {
  channel.onopen = channel.onmessage = channel.onclose = channel.onbufferedamountlow = null;
}
