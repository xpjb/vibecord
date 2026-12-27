// P2P WebRTC voice + screen-share livestream mesh for Vibenet WASM client.
// Signaling rides over Vibenet's authenticated /ws via ClientFrame::RtcSignal.

class VibecordRtc {
  constructor() {
    this.selfDeviceId = "";
    this.iceServers = [{ urls: ["stun:stun.l.google.com:19302"] }];
    this.sendSignal = null;
    this.onStreamChanged = null;
    this.onSpeaking = null;
    this.onWatchedCleared = null;
    this.localAudio = null;
    this.audioCtx = null;
    this.vadNodes = new Map(); // deviceId -> { source, analyser, buf, speaking, hold }
    this.vadTimer = null;
    this.screenStream = null;
    this.watchedStreams = new Set();
    this.remoteVideoStreams = new Map(); // deviceId -> MediaStream
    this.videoCards = new Map(); // deviceId -> { cardEl, videoEl }
    this.muted = false;
    this.deafened = false;
    this.inVoice = false;
    this.joiningVoice = false;
    this.joinPromise = Promise.resolve();
    this.desiredPeers = [];
    this.peers = new Map(); // deviceId -> { pc, audioEl, makingOffer, pendingCandidates, signalChain }
    this.stageEl = document.getElementById("stream-stage");
    this.videoHost = document.getElementById("stream-videos");
  }

  configure(selfDeviceId, iceServersJson, sendSignal, onStreamChanged, onSpeaking, onWatchedCleared) {
    this.selfDeviceId = selfDeviceId || "";
    try {
      const parsed = JSON.parse(iceServersJson);
      if (Array.isArray(parsed) && parsed.length > 0) {
        this.iceServers = parsed;
      }
    } catch {}
    this.sendSignal = sendSignal;
    this.onStreamChanged = onStreamChanged;
    this.onSpeaking = onSpeaking || null;
    this.onWatchedCleared = onWatchedCleared || null;
  }

  _ensureAudioCtx() {
    if (!this.audioCtx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      if (Ctx) this.audioCtx = new Ctx();
    }
    if (this.audioCtx && this.audioCtx.state === "suspended") {
      this.audioCtx.resume().catch(() => {});
    }
    return this.audioCtx;
  }

  playCue(name) {
    const ctx = this._ensureAudioCtx();
    if (!ctx) return;
    const cues = {
      join: [[523.25, 0.0, 0.075], [659.25, 0.065, 0.11]],
      leave: [[493.88, 0.0, 0.075], [349.23, 0.065, 0.115]],
      peer_join: [[587.33, 0.0, 0.06], [783.99, 0.055, 0.085]],
      peer_leave: [[523.25, 0.0, 0.06], [392.0, 0.055, 0.085]],
      mute: [[330.0, 0.0, 0.05], [247.0, 0.045, 0.065]],
      unmute: [[392.0, 0.0, 0.05], [523.25, 0.045, 0.065]],
      deafen: [[293.66, 0.0, 0.06], [196.0, 0.055, 0.085]],
      undeafen: [[293.66, 0.0, 0.06], [440.0, 0.055, 0.085]],
    };
    const notes = cues[name];
    if (!notes) return;
    const now = ctx.currentTime + 0.005;
    for (const [freq, delay, dur] of notes) {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = "sine";
      osc.frequency.setValueAtTime(freq, now + delay);
      gain.gain.setValueAtTime(0.0001, now + delay);
      gain.gain.linearRampToValueAtTime(0.14, now + delay + 0.012);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + delay + dur);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(now + delay);
      osc.stop(now + delay + dur + 0.015);
    }
  }

  _attachVad(deviceId, stream) {
    if (!deviceId || !stream) return;
    this._detachVad(deviceId);
    const ctx = this._ensureAudioCtx();
    if (!ctx) return;
    try {
      const source = ctx.createMediaStreamSource(stream);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 256;
      source.connect(analyser);
      this.vadNodes.set(deviceId, {
        source,
        analyser,
        buf: new Float32Array(analyser.fftSize),
        speaking: false,
        hold: 0,
      });
      this._ensureVadLoop();
    } catch {}
  }

  _detachVad(deviceId) {
    const node = this.vadNodes.get(deviceId);
    if (!node) return;
    this.vadNodes.delete(deviceId);
    try { node.source.disconnect(); } catch {}
    if (node.speaking && this.onSpeaking) {
      this.onSpeaking(deviceId, false);
    }
    if (this.vadNodes.size === 0 && this.vadTimer) {
      clearInterval(this.vadTimer);
      this.vadTimer = null;
    }
  }

  _ensureVadLoop() {
    if (this.vadTimer) return;
    this.vadTimer = window.setInterval(() => {
      for (const [id, node] of this.vadNodes) {
        let active = false;
        if (!(id === this.selfDeviceId && this.muted)) {
          node.analyser.getFloatTimeDomainData(node.buf);
          let sum = 0;
          for (let i = 0; i < node.buf.length; i++) {
            const v = node.buf[i];
            sum += v * v;
          }
          const rms = Math.sqrt(sum / node.buf.length);
          if (rms > 0.018) {
            node.hold = 4;
            active = true;
          } else if (node.hold > 0) {
            node.hold -= 1;
            active = true;
          }
        } else {
          node.hold = 0;
        }
        if (active !== node.speaking) {
          node.speaking = active;
          if (this.onSpeaking) this.onSpeaking(id, active);
        }
      }
    }, 80);
  }

  joinVoice(peerDeviceIdsJson) {
    this.inVoice = true;
    this._parseDesiredPeers(peerDeviceIdsJson);
    const run = async () => {
      if (!this.localAudio) {
        this.joiningVoice = true;
        try {
          const stream = await navigator.mediaDevices.getUserMedia({
            audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
            video: false,
          });
          if (!this.inVoice) {
            for (const t of stream.getTracks()) t.stop();
            return;
          }
          this.localAudio = stream;
          for (const t of this.localAudio.getAudioTracks()) {
            t.enabled = !this.muted;
          }
          if (this.selfDeviceId) {
            this._attachVad(this.selfDeviceId, this.localAudio);
          }
        } catch (err) {
          console.warn("Microphone unavailable; joining voice listen-only:", err);
        } finally {
          this.joiningVoice = false;
        }
      }
      if (!this.inVoice) return;
      this._syncDesiredPeers();
    };
    this.joinPromise = run();
    return this.joinPromise;
  }

  _parseDesiredPeers(peerDeviceIdsJson) {
    try {
      const parsed = JSON.parse(peerDeviceIdsJson);
      if (Array.isArray(parsed)) {
        this.desiredPeers = parsed.filter((id) => id && id !== this.selfDeviceId);
      }
    } catch {}
  }

  syncPeers(peerDeviceIdsJson) {
    this._parseDesiredPeers(peerDeviceIdsJson);
    if (!this.inVoice || this.joiningVoice) return;
    this._syncDesiredPeers();
  }

  _syncDesiredPeers() {
    const keep = new Set(this.desiredPeers);

    for (const [id] of this.peers) {
      if (!keep.has(id)) {
        this._closePeer(id);
      }
    }
    for (const id of keep) {
      if (!this.peers.has(id)) {
        const shouldInitiate = this.selfDeviceId < id;
        this._ensurePeer(id, shouldInitiate);
      }
    }
  }

  leaveVoice() {
    this.inVoice = false;
    this.joiningVoice = false;
    this.desiredPeers = [];
    this.watchedStreams.clear();
    this.remoteVideoStreams.clear();
    for (const id of Array.from(this.vadNodes.keys())) {
      this._detachVad(id);
    }
    for (const [id] of Array.from(this.peers)) {
      this._closePeer(id);
    }
    if (this.screenStream) {
      for (const t of this.screenStream.getTracks()) t.stop();
      this.screenStream = null;
    }
    if (this.localAudio) {
      for (const t of this.localAudio.getTracks()) t.stop();
      this.localAudio = null;
    }
    this._syncWatchedCards();
  }

  setMuted(muted) {
    this.muted = !!muted;
    if (this.localAudio) {
      for (const t of this.localAudio.getAudioTracks()) {
        t.enabled = !this.muted;
      }
    }
  }

  setDeafened(deafened) {
    this.deafened = !!deafened;
    for (const peer of this.peers.values()) {
      if (peer.audioEl) peer.audioEl.muted = this.deafened;
    }
    for (const [id, entry] of this.videoCards) {
      if (entry.videoEl) entry.videoEl.muted = id === this.selfDeviceId || this.deafened;
    }
  }

  setWatchedStreams(deviceIdsJson) {
    this.watchedStreams.clear();
    try {
      const parsed = JSON.parse(deviceIdsJson);
      if (Array.isArray(parsed)) {
        for (const id of parsed) {
          if (id) this.watchedStreams.add(id);
        }
      }
    } catch {}
    this._syncWatchedCards();
  }

  hideStage() {
    this.watchedStreams.clear();
    this._syncWatchedCards();
    if (this.onWatchedCleared) this.onWatchedCleared();
  }

  async toggleScreenShare() {
    if (this.screenStream) {
      this._stopScreenShare();
      return false;
    }
    try {
      const stream = await navigator.mediaDevices.getDisplayMedia({
        video: { frameRate: { ideal: 60, max: 60 } },
        audio: true,
      });
      this.screenStream = stream;
      const [videoTrack] = stream.getVideoTracks();
      if (videoTrack) {
        videoTrack.addEventListener("ended", () => this._stopScreenShare());
      }
      for (const [id, peer] of this.peers) {
        for (const track of stream.getTracks()) {
          peer.pc.addTrack(track, stream);
        }
        await this._renegotiate(id, peer);
      }
      if (this.onStreamChanged) this.onStreamChanged(true);
      this._syncWatchedCards();
      return true;
    } catch (err) {
      console.warn("Screen share cancelled or failed:", err);
      return false;
    }
  }

  _stopScreenShare() {
    if (!this.screenStream) return;
    const tracks = this.screenStream.getTracks();
    this.screenStream = null;
    for (const [id, peer] of this.peers) {
      for (const sender of peer.pc.getSenders()) {
        if (sender.track && tracks.includes(sender.track)) {
          try { peer.pc.removeTrack(sender); } catch {}
        }
      }
      this._renegotiate(id, peer);
    }
    for (const t of tracks) t.stop();
    this.watchedStreams.delete(this.selfDeviceId);
    this._syncWatchedCards();
    if (this.onStreamChanged) this.onStreamChanged(false);
  }

  handleSignal(fromDeviceId, payloadJson) {
    if (!this.inVoice) return;
    let payload;
    try {
      payload = JSON.parse(payloadJson);
    } catch {
      return;
    }
    this.joinPromise.then(() => {
      if (!this.inVoice) return;
      const peer = this._ensurePeer(fromDeviceId, false);
      peer.signalChain = peer.signalChain.then(() => this._processSignal(fromDeviceId, peer, payload));
    });
  }

  async _processSignal(fromDeviceId, peer, payload) {
    const pc = peer.pc;
    if (pc.signalingState === "closed") return;
    const polite = this.selfDeviceId > fromDeviceId;

    try {
      if (payload.sdp) {
        const desc = new RTCSessionDescription(payload.sdp);
        const offerCollision =
          desc.type === "offer" && (peer.makingOffer || pc.signalingState !== "stable");
        if (offerCollision && !polite) {
          return;
        }
        await pc.setRemoteDescription(desc);
        if (peer.pendingCandidates.length > 0) {
          const queued = peer.pendingCandidates.splice(0);
          for (const c of queued) {
            try {
              await pc.addIceCandidate(new RTCIceCandidate(c));
            } catch (err) {
              console.warn("Queued ICE candidate failed with", fromDeviceId, err);
            }
          }
        }
        if (desc.type === "offer") {
          const answer = await pc.createAnswer();
          await pc.setLocalDescription(answer);
          this._emitSignal(fromDeviceId, { sdp: pc.localDescription });
        }
      } else if (payload.candidate) {
        if (!pc.remoteDescription) {
          peer.pendingCandidates.push(payload.candidate);
        } else {
          await pc.addIceCandidate(new RTCIceCandidate(payload.candidate));
        }
      }
    } catch (err) {
      console.warn("WebRTC signal error with", fromDeviceId, err);
    }
  }

  _ensurePeer(deviceId, initiate) {
    if (this.peers.has(deviceId)) return this.peers.get(deviceId);
    const pc = new RTCPeerConnection({ iceServers: this.iceServers });
    const peer = {
      pc,
      audioEl: null,
      videoEl: null,
      cardEl: null,
      makingOffer: false,
      pendingCandidates: [],
      signalChain: Promise.resolve(),
    };
    this.peers.set(deviceId, peer);

    if (this.localAudio && this.localAudio.getAudioTracks().length > 0) {
      for (const track of this.localAudio.getAudioTracks()) {
        pc.addTrack(track, this.localAudio);
      }
    } else if (initiate) {
      pc.addTransceiver("audio", { direction: "recvonly" });
    }
    if (this.screenStream) {
      for (const track of this.screenStream.getTracks()) {
        pc.addTrack(track, this.screenStream);
      }
    }

    pc.oniceconnectionstatechange = () => {
      console.info("[voice] peer", deviceId, "ice:", pc.iceConnectionState, "conn:", pc.connectionState);
    };

    pc.onicecandidate = (ev) => {
      if (ev.candidate) {
        this._emitSignal(deviceId, { candidate: ev.candidate });
      }
    };

    pc.ontrack = (ev) => {
      const stream = ev.streams[0] || new MediaStream([ev.track]);
      if (ev.track.kind === "audio") {
        if (!peer.audioEl) {
          const audio = document.createElement("audio");
          audio.autoplay = true;
          audio.playsInline = true;
          audio.muted = this.deafened;
          document.body.appendChild(audio);
          peer.audioEl = audio;
        }
        peer.audioEl.srcObject = stream;
        peer.audioEl.play().catch((err) => console.warn("Remote audio play blocked:", err));
        this._attachVad(deviceId, stream);
      } else if (ev.track.kind === "video") {
        this.remoteVideoStreams.set(deviceId, stream);
        this._syncWatchedCards();
        ev.track.addEventListener("ended", () => {
          if (this.remoteVideoStreams.get(deviceId) === stream) {
            this.remoteVideoStreams.delete(deviceId);
            this._syncWatchedCards();
          }
        });
        ev.track.addEventListener("mute", () => {
          if (ev.track.readyState === "ended" && this.remoteVideoStreams.get(deviceId) === stream) {
            this.remoteVideoStreams.delete(deviceId);
            this._syncWatchedCards();
          }
        });
      }
    };

    if (initiate) {
      this._renegotiate(deviceId, peer);
    }
    return peer;
  }

  async _renegotiate(deviceId, peer) {
    try {
      peer.makingOffer = true;
      const offer = await peer.pc.createOffer();
      await peer.pc.setLocalDescription(offer);
      this._emitSignal(deviceId, { sdp: peer.pc.localDescription });
    } catch (err) {
      console.warn("WebRTC offer failed:", err);
    } finally {
      peer.makingOffer = false;
    }
  }

  _emitSignal(toDeviceId, payload) {
    if (this.sendSignal) {
      this.sendSignal(toDeviceId, JSON.stringify(payload));
    }
  }

  _syncWatchedCards() {
    if (!this.videoHost || !this.stageEl) return;
    const desired = new Map();
    for (const id of this.watchedStreams) {
      if (id === this.selfDeviceId && this.screenStream) {
        desired.set(id, this.screenStream);
      } else if (this.remoteVideoStreams.has(id)) {
        desired.set(id, this.remoteVideoStreams.get(id));
      }
    }
    for (const [id, entry] of Array.from(this.videoCards)) {
      if (!desired.has(id)) {
        entry.cardEl.remove();
        this.videoCards.delete(id);
      }
    }
    for (const [id, stream] of desired) {
      let entry = this.videoCards.get(id);
      if (!entry) {
        const card = document.createElement("div");
        card.className = "stream-card";
        const video = document.createElement("video");
        video.autoplay = true;
        video.playsInline = true;
        video.controls = true;
        video.muted = id === this.selfDeviceId || this.deafened;
        card.appendChild(video);
        this.videoHost.appendChild(card);
        entry = { cardEl: card, videoEl: video };
        this.videoCards.set(id, entry);
      }
      if (entry.videoEl.srcObject !== stream) {
        entry.videoEl.srcObject = stream;
      }
      entry.videoEl.muted = id === this.selfDeviceId || this.deafened;
    }
    this.stageEl.hidden = this.videoCards.size === 0;
  }

  _closePeer(deviceId) {
    this._detachVad(deviceId);
    this.remoteVideoStreams.delete(deviceId);
    const peer = this.peers.get(deviceId);
    if (!peer) return;
    this.peers.delete(deviceId);
    try { peer.pc.close(); } catch {}
    if (peer.audioEl) peer.audioEl.remove();
    this._syncWatchedCards();
  }
}

window.__vibecordRtc = new VibecordRtc();

window.__vibecordPickFile = (onPicked) => {
  const input = document.createElement("input");
  input.type = "file";
  input.onchange = async () => {
    const file = input.files && input.files[0];
    if (!file) return;
    const buf = await file.arrayBuffer();
    onPicked(file.name, file.type || "application/octet-stream", new Uint8Array(buf));
  };
  input.click();
};

class VibecordIme {
  constructor() {
    this.el = document.getElementById("mobile-ime");
    this.onSync = null;
    this.onEnter = null;
    this.onPasteText = null;
    this.onPasteImage = null;
    this.onDropFile = null;
    this.onDragHover = null;
    this.dragDepth = 0;
    this.composing = false;
    this.compStart = -1;
    this.multiline = false;
    this.lastText = "";
    this.lastAnchor = 0;
    this.lastFocus = 0;
    this.lastEnterAt = 0;
    this.lastPasteAt = 0;
    const hasFiles = (dt) => dt && dt.types && Array.from(dt.types).includes("Files");
    window.addEventListener("dragenter", (ev) => {
      if (!hasFiles(ev.dataTransfer)) return;
      ev.preventDefault();
      this.dragDepth += 1;
      if (this.dragDepth === 1 && this.onDragHover) this.onDragHover(true);
    });
    window.addEventListener("dragover", (ev) => {
      if (!hasFiles(ev.dataTransfer)) return;
      ev.preventDefault();
      if (ev.dataTransfer) ev.dataTransfer.dropEffect = "copy";
    });
    window.addEventListener("dragleave", (ev) => {
      if (this.dragDepth <= 0) return;
      this.dragDepth -= 1;
      if (this.dragDepth === 0 && this.onDragHover) this.onDragHover(false);
    });
    window.addEventListener("drop", (ev) => {
      const hadDrag = this.dragDepth > 0;
      this.dragDepth = 0;
      if (hadDrag && this.onDragHover) this.onDragHover(false);
      const dt = ev.dataTransfer;
      if (!dt || !dt.files || dt.files.length === 0) return;
      ev.preventDefault();
      const file = dt.files[0];
      if (!file || !this.onDropFile) return;
      file.arrayBuffer().then((buf) => {
        this.onDropFile(file.name || "drop.bin", file.type || "application/octet-stream", new Uint8Array(buf));
      });
    });
    // Let browser fire native `paste` on Ctrl/Cmd+V without winit calling preventDefault() on the canvas.
    window.addEventListener("keydown", (ev) => {
      if (window.__vibecordMedia && window.__vibecordMedia.isOpen()) return;
      if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && (ev.key === "v" || ev.key === "V" || ev.code === "KeyV")) {
        const active = document.activeElement;
        if (active && active.tagName === "CANVAS") {
          ev.stopPropagation();
          const before = this.lastPasteAt;
          setTimeout(() => {
            if (this.lastPasteAt === before) this.requestPaste();
          }, 60);
        }
      }
    }, true);
    window.addEventListener("paste", (ev) => {
      if (window.__vibecordMedia && window.__vibecordMedia.isOpen()) return;
      const dt = ev.clipboardData;
      if (!dt) return;
      if (dt.items && this.onPasteImage) {
        for (const item of dt.items) {
          if (item.kind === "file" && item.type && item.type.startsWith("image/")) {
            const file = item.getAsFile();
            if (file) {
              ev.preventDefault();
              this.lastPasteAt = performance.now();
              file.arrayBuffer().then((buf) => {
                this.onPasteImage(file.name || "paste.png", file.type, new Uint8Array(buf));
              });
              return;
            }
          }
        }
      }
      if (dt.files && dt.files.length > 0 && this.onPasteImage) {
        for (const file of dt.files) {
          const isImg = (file.type && file.type.startsWith("image/")) || /\.(png|jpe?g|webp|gif|avif|bmp)$/i.test(file.name || "");
          if (isImg) {
            ev.preventDefault();
            this.lastPasteAt = performance.now();
            file.arrayBuffer().then((buf) => {
              this.onPasteImage(file.name || "paste.png", file.type || "image/png", new Uint8Array(buf));
            });
            return;
          }
        }
      }
      const txt = dt.getData("text/plain");
      if (txt && this.onPasteText) {
        ev.preventDefault();
        this.lastPasteAt = performance.now();
        this.onPasteText(txt);
      }
    });
    if (this.el) {
      const triggerEnter = (shift) => {
        const now = performance.now();
        if (now - this.lastEnterAt < 120) return;
        this.lastEnterAt = now;
        this.composing = false;
        this.compStart = -1;
        this._emit(-1, -1);
        if (this.onEnter) this.onEnter(!!shift);
        this.el.focus({ preventScroll: true });
      };
      this.el.addEventListener("compositionstart", () => {
        this.composing = true;
        this.compStart = this.el.selectionStart ?? 0;
      });
      this.el.addEventListener("compositionupdate", (ev) => {
        this.composing = true;
        const dataLen = typeof ev.data === "string" ? ev.data.length : 0;
        const end = this.el.selectionEnd ?? this.el.value.length;
        const start = this.compStart >= 0 ? Math.min(this.compStart, end) : Math.max(0, end - dataLen);
        this._emit(start, end);
      });
      this.el.addEventListener("compositionend", () => {
        this.composing = false;
        this.compStart = -1;
        this._emit(-1, -1);
      });
      this.el.addEventListener("beforeinput", (ev) => {
        if (
          ev.inputType === "insertLineBreak" ||
          (ev.inputType === "insertText" && ev.data === "\n")
        ) {
          ev.preventDefault();
          triggerEnter(false);
        }
      });
      this.el.addEventListener("input", (ev) => {
        const isNewlineInput =
          ev.inputType === "insertLineBreak" ||
          (ev.inputType !== "insertFromPaste" && ev.data === "\n");
        if (isNewlineInput && this.onEnter) {
          const val = this.el.value;
          const pos = this.el.selectionStart ?? val.length;
          if (pos > 0 && val[pos - 1] === "\n") {
            const cleaned = val.slice(0, pos - 1) + val.slice(pos);
            this.el.value = cleaned;
            this.el.setSelectionRange(pos - 1, pos - 1);
          }
          triggerEnter(false);
          return;
        }
        if (this.composing) {
          const end = this.el.selectionEnd ?? this.el.value.length;
          const start = this.compStart >= 0 ? Math.min(this.compStart, end) : -1;
          this._emit(start, start >= 0 ? end : -1);
        } else {
          this._emit(-1, -1);
        }
      });
      this.el.addEventListener("keydown", (ev) => {
        const isEnter = ev.key === "Enter" || ev.keyCode === 13;
        if (isEnter && (!this.multiline || !ev.shiftKey)) {
          ev.preventDefault();
          triggerEnter(!!ev.shiftKey);
        }
      });
      document.addEventListener("selectionchange", () => {
        if (document.activeElement !== this.el || this.composing) return;
        const start = this.el.selectionStart ?? 0;
        const end = this.el.selectionEnd ?? start;
        if (this.el.value === this.lastText && start === this.lastAnchor && end === this.lastFocus) return;
        this._emit(-1, -1);
      });
    }
  }

  _emit(compStart, compEnd) {
    if (!this.el || !this.onSync) return;
    const text = this.el.value;
    const start = this.el.selectionStart ?? text.length;
    const end = this.el.selectionEnd ?? start;
    const anchor = this.el.selectionDirection === "backward" ? end : start;
    const focus = this.el.selectionDirection === "backward" ? start : end;
    this.lastText = text;
    this.lastAnchor = anchor;
    this.lastFocus = focus;
    this.onSync(text, anchor, focus, compStart, compEnd);
  }

  configure(onSync, onEnter, onPasteText, onPasteImage, onDropFile, onDragHover) {
    this.onSync = onSync;
    this.onEnter = onEnter;
    this.onPasteText = onPasteText || null;
    this.onPasteImage = onPasteImage || null;
    this.onDropFile = onDropFile || null;
    this.onDragHover = onDragHover || null;
  }

  focus(multiline, text, anchorU16, focusU16) {
    if (!this.el) return;
    const canvas = document.querySelector("canvas");
    if (canvas) canvas.removeAttribute("tabindex");
    this.multiline = !!multiline;
    this.composing = false;
    this.compStart = -1;
    this.el.enterKeyHint = multiline ? "send" : "done";
    this.sync(text ?? "", anchorU16 ?? 0, focusU16 ?? 0, true);
    if (document.activeElement !== this.el) {
      this.el.focus({ preventScroll: true });
    }
  }

  sync(text, anchorU16, focusU16, force) {
    if (!this.el || (this.composing && !force)) return;
    if (force) {
      this.composing = false;
      this.compStart = -1;
    }
    const next = text ?? "";
    const len = next.length;
    const a = Math.max(0, Math.min(len, anchorU16 ?? len));
    const f = Math.max(0, Math.min(len, focusU16 ?? len));
    const lo = Math.min(a, f);
    const hi = Math.max(a, f);
    const dir = f < a ? "backward" : "forward";
    if (this.el.value !== next) {
      this.el.value = next;
    }
    if (this.el.selectionStart !== lo || this.el.selectionEnd !== hi) {
      try {
        this.el.setSelectionRange(lo, hi, dir);
      } catch {}
    }
    this.lastText = next;
    this.lastAnchor = a;
    this.lastFocus = f;
  }

  blur() {
    if (!this.el) return;
    this.composing = false;
    this.compStart = -1;
    this.el.blur();
    const canvas = document.querySelector("canvas");
    if (canvas && canvas.tabIndex < 0) canvas.tabIndex = 0;
  }

  async requestPaste() {
    if (performance.now() - this.lastPasteAt < 150) return;
    if (!navigator.clipboard) return;
    if (navigator.clipboard.read) {
      try {
        const items = await navigator.clipboard.read();
        if (performance.now() - this.lastPasteAt < 150) return;
        for (const item of items) {
          const imgType = item.types.find((t) => t.startsWith("image/"));
          if (imgType && this.onPasteImage) {
            const blob = await item.getType(imgType);
            const buf = await blob.arrayBuffer();
            const ext = imgType.split("/")[1] || "png";
            this.lastPasteAt = performance.now();
            this.onPasteImage(`paste.${ext}`, imgType, new Uint8Array(buf));
            return;
          }
        }
        for (const item of items) {
          if (item.types.includes("text/plain") && this.onPasteText) {
            const blob = await item.getType("text/plain");
            const txt = await blob.text();
            if (txt) {
              this.lastPasteAt = performance.now();
              this.onPasteText(txt);
              return;
            }
          }
        }
      } catch {}
    }
    if (navigator.clipboard.readText && this.onPasteText) {
      try {
        const txt = await navigator.clipboard.readText();
        if (txt && performance.now() - this.lastPasteAt >= 150) {
          this.lastPasteAt = performance.now();
          this.onPasteText(txt);
        }
      } catch {}
    }
  }
}

window.__vibecordIme = new VibecordIme();

class VibecordMedia {
  constructor() {
    this.root = document.getElementById("media-viewer");
    this.video = document.getElementById("mv-video");
    this.nameEl = document.getElementById("mv-name");
    this.subEl = document.getElementById("mv-sub");
    this.prevBtn = document.getElementById("mv-prev");
    this.nextBtn = document.getElementById("mv-next");
    this.playBtn = document.getElementById("mv-play");
    this.muteBtn = document.getElementById("mv-mute");
    this.volEl = document.getElementById("mv-vol");
    this.timeEl = document.getElementById("mv-time");
    this.seekEl = document.getElementById("mv-seek");
    this.bufEl = document.getElementById("mv-buf");
    this.progEl = document.getElementById("mv-prog");
    this.tipEl = document.getElementById("mv-tip");
    this.speedEl = document.getElementById("mv-speed");
    this.loopBtn = document.getElementById("mv-loop");
    this.pipBtn = document.getElementById("mv-pip");
    this.fsBtn = document.getElementById("mv-fs");
    this.dlBtn = document.getElementById("mv-download");
    this.closeBtn = document.getElementById("mv-close");
    this.stageEl = document.getElementById("mv-stage");
    this.onNav = null;
    this.onClose = null;
    this.blobUrls = new Map();
    this.current = null;
    this.seeking = false;
    this._bind();
  }

  _fmt(sec) {
    if (!Number.isFinite(sec) || sec < 0) return "0:00";
    const s = Math.floor(sec);
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${String(r).padStart(2, "0")}` : `${m}:${String(r).padStart(2, "0")}`;
  }

  _urlFor(id, mime, bytes) {
    if (this.blobUrls.has(id)) return this.blobUrls.get(id);
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const url = URL.createObjectURL(new Blob([copy], { type: mime || "application/octet-stream" }));
    this.blobUrls.set(id, url);
    return url;
  }

  _syncUi() {
    if (!this.video) return;
    const cur = this.video.currentTime || 0;
    const dur = this.video.duration || 0;
    this.playBtn.textContent = this.video.paused ? "Play" : "Pause";
    this.muteBtn.textContent = this.video.muted || this.video.volume === 0 ? "Unmute" : "Mute";
    this.timeEl.textContent = `${this._fmt(cur)} / ${this._fmt(dur)}`;
    this.progEl.style.width = dur > 0 ? `${Math.min(100, (cur / dur) * 100)}%` : "0%";
    if (dur > 0 && this.video.buffered && this.video.buffered.length > 0) {
      const end = this.video.buffered.end(this.video.buffered.length - 1);
      this.bufEl.style.width = `${Math.min(100, (end / dur) * 100)}%`;
    }
    this.loopBtn.classList.toggle("active", !!this.video.loop);
  }

  _seekFromClientX(clientX) {
    if (!this.video || !Number.isFinite(this.video.duration) || this.video.duration <= 0) return;
    const r = this.seekEl.getBoundingClientRect();
    const frac = Math.max(0, Math.min(1, (clientX - r.left) / Math.max(1, r.width)));
    this.video.currentTime = frac * this.video.duration;
    this._syncUi();
  }

  _bind() {
    if (!this.root || !this.video) return;
    const togglePlay = () => {
      if (this.video.paused) this.video.play().catch(() => {});
      else this.video.pause();
    };
    this.playBtn.addEventListener("click", togglePlay);
    this.video.addEventListener("click", togglePlay);
    this.video.addEventListener("dblclick", () => this.fsBtn.click());
    this.video.addEventListener("play", () => this._syncUi());
    this.video.addEventListener("pause", () => this._syncUi());
    this.video.addEventListener("timeupdate", () => this._syncUi());
    this.video.addEventListener("progress", () => this._syncUi());
    this.video.addEventListener("loadedmetadata", () => {
      if (this.current && this.video.videoWidth > 0) {
        const res = `${this.video.videoWidth}×${this.video.videoHeight}`;
        const dur = this._fmt(this.video.duration);
        this.subEl.textContent = [res, dur, this.current.meta].filter(Boolean).join("  ·  ");
      }
      this._syncUi();
    });
    this.muteBtn.addEventListener("click", () => {
      this.video.muted = !this.video.muted;
      this._syncUi();
    });
    this.volEl.addEventListener("input", () => {
      this.video.volume = parseFloat(this.volEl.value);
      this.video.muted = this.video.volume === 0;
      this._syncUi();
    });
    this.speedEl.addEventListener("change", () => {
      this.video.playbackRate = parseFloat(this.speedEl.value) || 1;
    });
    this.loopBtn.addEventListener("click", () => {
      this.video.loop = !this.video.loop;
      this._syncUi();
    });
    this.pipBtn.addEventListener("click", () => {
      if (document.pictureInPictureElement) document.exitPictureInPicture().catch(() => {});
      else if (this.video.requestPictureInPicture) this.video.requestPictureInPicture().catch(() => {});
    });
    this.fsBtn.addEventListener("click", () => {
      if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
      else if (this.root.requestFullscreen) this.root.requestFullscreen().catch(() => {});
    });
    this.dlBtn.addEventListener("click", () => {
      if (!this.current) return;
      const a = document.createElement("a");
      a.href = this.current.url;
      a.download = this.current.filename || "video.mp4";
      document.body.appendChild(a);
      a.click();
      a.remove();
    });
    this.closeBtn.addEventListener("click", () => this.closeVideo(true));
    this.stageEl.addEventListener("click", (ev) => {
      if (ev.target === this.stageEl) this.closeVideo(true);
    });
    this.prevBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (this.onNav) this.onNav(-1);
    });
    this.nextBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (this.onNav) this.onNav(1);
    });
    this.seekEl.addEventListener("pointerdown", (ev) => {
      this.seeking = true;
      this.seekEl.setPointerCapture(ev.pointerId);
      this._seekFromClientX(ev.clientX);
    });
    this.seekEl.addEventListener("pointermove", (ev) => {
      const r = this.seekEl.getBoundingClientRect();
      const frac = Math.max(0, Math.min(1, (ev.clientX - r.left) / Math.max(1, r.width)));
      if (Number.isFinite(this.video.duration) && this.video.duration > 0) {
        this.tipEl.style.display = "block";
        this.tipEl.style.left = `${frac * 100}%`;
        this.tipEl.textContent = this._fmt(frac * this.video.duration);
      }
      if (this.seeking) this._seekFromClientX(ev.clientX);
    });
    this.seekEl.addEventListener("pointerup", () => { this.seeking = false; });
    this.seekEl.addEventListener("pointerleave", () => { this.tipEl.style.display = "none"; });

    window.addEventListener("keydown", (ev) => {
      if (!this.isOpen()) return;
      ev.stopPropagation();
      const k = ev.key;
      if (k === "Escape") { ev.preventDefault(); this.closeVideo(true); return; }
      if (k === " " || k === "k" || k === "K") { ev.preventDefault(); togglePlay(); return; }
      if (k === "m" || k === "M") { ev.preventDefault(); this.muteBtn.click(); return; }
      if (k === "f" || k === "F") { ev.preventDefault(); this.fsBtn.click(); return; }
      if (k === "l" || k === "L") { ev.preventDefault(); this.video.currentTime = Math.min(this.video.duration || 0, this.video.currentTime + 10); return; }
      if (k === "j" || k === "J") { ev.preventDefault(); this.video.currentTime = Math.max(0, this.video.currentTime - 10); return; }
      if (k === "ArrowRight") { ev.preventDefault(); this.video.currentTime = Math.min(this.video.duration || 0, this.video.currentTime + 5); return; }
      if (k === "ArrowLeft") { ev.preventDefault(); this.video.currentTime = Math.max(0, this.video.currentTime - 5); return; }
      if (k === "ArrowUp") { ev.preventDefault(); this.video.volume = Math.min(1, this.video.volume + 0.1); this.volEl.value = String(this.video.volume); this.video.muted = false; this._syncUi(); return; }
      if (k === "ArrowDown") { ev.preventDefault(); this.video.volume = Math.max(0, this.video.volume - 0.1); this.volEl.value = String(this.video.volume); this._syncUi(); return; }
      if (k === "," && this.video.paused) { ev.preventDefault(); this.video.currentTime = Math.max(0, this.video.currentTime - 1 / 30); return; }
      if (k === "." && this.video.paused) { ev.preventDefault(); this.video.currentTime = Math.min(this.video.duration || 0, this.video.currentTime + 1 / 30); return; }
      if (k >= "0" && k <= "9" && Number.isFinite(this.video.duration)) {
        ev.preventDefault();
        this.video.currentTime = (parseInt(k, 10) / 10) * this.video.duration;
      }
    }, true);
  }

  configure(onNav, onClose) {
    this.onNav = onNav || null;
    this.onClose = onClose || null;
  }

  isOpen() {
    return !!(this.root && !this.root.hidden);
  }

  saveFile(filename, mime, bytes) {
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const url = URL.createObjectURL(new Blob([copy], { type: mime || "application/octet-stream" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = filename || "download.bin";
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10000);
  }

  openExternal(filename, mime, bytes) {
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const url = URL.createObjectURL(new Blob([copy], { type: mime || "application/octet-stream" }));
    window.open(url, "_blank", "noopener");
  }

  async decodeImage(id, mime, bytes, cb) {
    try {
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      const blob = new Blob([copy], { type: mime || "image/png" });
      const bmp = await createImageBitmap(blob);
      const w = bmp.width;
      const h = bmp.height;
      const canvas = document.createElement("canvas");
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext("2d");
      ctx.drawImage(bmp, 0, 0);
      bmp.close();
      const imgData = ctx.getImageData(0, 0, w, h);
      cb(id, w, h, new Uint8Array(imgData.data.buffer));
    } catch {}
  }

  extractVideoPoster(id, mime, bytes, cb) {
    try {
      const url = this._urlFor(id, mime, bytes);
      const v = document.createElement("video");
      v.muted = true;
      v.playsInline = true;
      v.preload = "auto";
      v.src = url;
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        try {
          const vw = v.videoWidth || 0;
          const vh = v.videoHeight || 0;
          const dur = Number.isFinite(v.duration) ? v.duration : 0;
          if (vw > 0 && vh > 0) {
            const scale = Math.min(1, 640 / vw);
            const w = Math.max(2, Math.round(vw * scale));
            const h = Math.max(2, Math.round(vh * scale));
            const canvas = document.createElement("canvas");
            canvas.width = w;
            canvas.height = h;
            const ctx = canvas.getContext("2d");
            ctx.drawImage(v, 0, 0, w, h);
            const imgData = ctx.getImageData(0, 0, w, h);
            cb(id, w, h, new Uint8Array(imgData.data.buffer), dur);
          }
        } catch {}
        v.removeAttribute("src");
        v.load();
      };
      v.addEventListener("loadeddata", () => {
        if (v.duration && v.duration > 0.25) {
          v.currentTime = 0.15;
        } else {
          finish();
        }
      }, { once: true });
      v.addEventListener("seeked", finish, { once: true });
      v.addEventListener("error", () => { done = true; }, { once: true });
    } catch {}
  }

  openVideo(id, filename, mime, bytes, meta, hasPrev, hasNext) {
    if (!this.root || !this.video) return;
    const url = this._urlFor(id, mime, bytes);
    this.current = { id, filename, mime, meta, url };
    this.nameEl.textContent = filename || "video";
    this.subEl.textContent = meta || "";
    this.prevBtn.hidden = !hasPrev;
    this.nextBtn.hidden = !hasNext;
    this.pipBtn.hidden = !document.pictureInPictureEnabled;
    this.speedEl.value = "1";
    this.video.playbackRate = 1;
    this.video.src = url;
    this.root.hidden = false;
    this.video.play().catch(() => {});
    this._syncUi();
  }

  closeVideo(notify) {
    if (!this.root || this.root.hidden) return;
    if (document.fullscreenElement === this.root) {
      document.exitFullscreen().catch(() => {});
    }
    this.video.pause();
    this.video.removeAttribute("src");
    this.video.load();
    this.root.hidden = true;
    this.current = null;
    const canvas = document.querySelector("canvas");
    if (canvas) canvas.focus({ preventScroll: true });
    if (notify && this.onClose) this.onClose();
  }
}

window.__vibecordMedia = new VibecordMedia();
