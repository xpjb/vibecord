// P2P WebRTC voice + screen-share livestream mesh for Vibenet WASM client.
// Signaling rides over Vibenet's authenticated /ws via ClientFrame::RtcSignal.

class VibenetRtc {
  constructor() {
    this.selfDeviceId = "";
    this.iceServers = [{ urls: ["stun:stun.l.google.com:19302"] }];
    this.sendSignal = null;
    this.onStreamChanged = null;
    this.sendFrame = null;
    this.localAudio = null;
    this.screenStream = null;
    this.captureTimer = null;
    this.captureVideo = null;
    this.captureCanvas = null;
    this.muted = false;
    this.deafened = false;
    this.peers = new Map(); // deviceId -> { pc, audioEl, videoEl, makingOffer }
    this.stageEl = document.getElementById("stream-stage");
    this.videoHost = document.getElementById("stream-videos");
  }

  configure(selfDeviceId, iceServersJson, sendSignal, onStreamChanged, sendFrame) {
    this.selfDeviceId = selfDeviceId || "";
    try {
      const parsed = JSON.parse(iceServersJson);
      if (Array.isArray(parsed) && parsed.length > 0) {
        this.iceServers = parsed;
      }
    } catch {}
    this.sendSignal = sendSignal;
    this.onStreamChanged = onStreamChanged;
    this.sendFrame = sendFrame || null;
  }

  async joinVoice(peerDeviceIdsJson) {
    if (!this.localAudio) {
      try {
        this.localAudio = await navigator.mediaDevices.getUserMedia({
          audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
          video: false,
        });
        for (const t of this.localAudio.getAudioTracks()) {
          t.enabled = !this.muted;
        }
      } catch (err) {
        console.warn("Microphone unavailable; joining voice listen-only:", err);
      }
    }
    this.syncPeers(peerDeviceIdsJson);
  }

  syncPeers(peerDeviceIdsJson) {
    let targetIds = [];
    try {
      targetIds = JSON.parse(peerDeviceIdsJson);
    } catch {}
    const keep = new Set(targetIds.filter((id) => id && id !== this.selfDeviceId));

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
    this._stopRelayCapture();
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
    this._refreshStageVisibility();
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
      if (peer.videoEl) peer.videoEl.muted = this.deafened;
    }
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
      this._startRelayCapture(stream);
      if (this.onStreamChanged) this.onStreamChanged(true);
      return true;
    } catch (err) {
      console.warn("Screen share cancelled or failed:", err);
      return false;
    }
  }

  _startRelayCapture(stream) {
    this._stopRelayCapture();
    if (!this.sendFrame) return;
    const video = document.createElement("video");
    video.srcObject = stream;
    video.muted = true;
    video.playsInline = true;
    video.play().catch(() => {});
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    this.captureVideo = video;
    this.captureCanvas = canvas;
    let inflight = false;
    this.captureTimer = window.setInterval(() => {
      if (inflight || !this.screenStream || !video.videoWidth || !video.videoHeight) return;
      const maxW = 960;
      const scale = Math.min(1, maxW / video.videoWidth);
      const w = Math.max(16, Math.round(video.videoWidth * scale));
      const h = Math.max(16, Math.round(video.videoHeight * scale));
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      ctx.drawImage(video, 0, 0, w, h);
      inflight = true;
      canvas.toBlob(
        async (blob) => {
          try {
            if (blob && this.sendFrame && this.screenStream) {
              const buf = await blob.arrayBuffer();
              this.sendFrame(new Uint8Array(buf));
            }
          } finally {
            inflight = false;
          }
        },
        "image/jpeg",
        0.72
      );
    }, 85);
  }

  _stopRelayCapture() {
    if (this.captureTimer) {
      window.clearInterval(this.captureTimer);
      this.captureTimer = null;
    }
    if (this.captureVideo) {
      this.captureVideo.srcObject = null;
      this.captureVideo = null;
    }
    this.captureCanvas = null;
  }

  _stopScreenShare() {
    this._stopRelayCapture();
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
    if (this.onStreamChanged) this.onStreamChanged(false);
  }

  async handleSignal(fromDeviceId, payloadJson) {
    let payload;
    try {
      payload = JSON.parse(payloadJson);
    } catch {
      return;
    }
    const peer = this._ensurePeer(fromDeviceId, false);
    const pc = peer.pc;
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
        if (desc.type === "offer") {
          const answer = await pc.createAnswer();
          await pc.setLocalDescription(answer);
          this._emitSignal(fromDeviceId, { sdp: pc.localDescription });
        }
      } else if (payload.candidate) {
        await pc.addIceCandidate(new RTCIceCandidate(payload.candidate));
      }
    } catch (err) {
      console.warn("WebRTC signal error with", fromDeviceId, err);
    }
  }

  _ensurePeer(deviceId, initiate) {
    if (this.peers.has(deviceId)) return this.peers.get(deviceId);
    const pc = new RTCPeerConnection({ iceServers: this.iceServers });
    const peer = { pc, audioEl: null, videoEl: null, cardEl: null, makingOffer: false };
    this.peers.set(deviceId, peer);

    if (this.localAudio) {
      for (const track of this.localAudio.getTracks()) {
        pc.addTrack(track, this.localAudio);
      }
    }
    if (this.screenStream) {
      for (const track of this.screenStream.getTracks()) {
        pc.addTrack(track, this.screenStream);
      }
    }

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
      } else if (ev.track.kind === "video") {
        this._mountVideo(deviceId, peer, stream);
        ev.track.addEventListener("ended", () => this._unmountVideo(peer));
        ev.track.addEventListener("mute", () => {
          if (ev.track.readyState === "ended") this._unmountVideo(peer);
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

  _mountVideo(deviceId, peer, stream) {
    if (!this.videoHost) return;
    if (!peer.cardEl) {
      const card = document.createElement("div");
      card.className = "stream-card";
      const video = document.createElement("video");
      video.autoplay = true;
      video.playsInline = true;
      video.controls = true;
      video.muted = this.deafened;
      card.appendChild(video);
      this.videoHost.appendChild(card);
      peer.cardEl = card;
      peer.videoEl = video;
    }
    peer.videoEl.srcObject = stream;
    this._refreshStageVisibility();
  }

  _unmountVideo(peer) {
    if (peer.cardEl) {
      peer.cardEl.remove();
      peer.cardEl = null;
      peer.videoEl = null;
    }
    this._refreshStageVisibility();
  }

  _closePeer(deviceId) {
    const peer = this.peers.get(deviceId);
    if (!peer) return;
    this.peers.delete(deviceId);
    try { peer.pc.close(); } catch {}
    if (peer.audioEl) peer.audioEl.remove();
    this._unmountVideo(peer);
  }

  _refreshStageVisibility() {
    if (!this.stageEl || !this.videoHost) return;
    this.stageEl.hidden = this.videoHost.children.length === 0;
  }
}

window.__vibenetRtc = new VibenetRtc();

window.__vibenetPickFile = (onPicked) => {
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

class VibenetIme {
  constructor() {
    this.el = document.getElementById("mobile-ime");
    this.onText = null;
    this.onBackspace = null;
    this.onEnter = null;
    this.composing = false;
    if (this.el) {
      this.el.addEventListener("compositionstart", () => {
        this.composing = true;
      });
      this.el.addEventListener("compositionend", () => {
        this.composing = false;
        this._flush();
      });
      this.el.addEventListener("input", (ev) => {
        if (this.composing) return;
        if (ev.inputType === "deleteContentBackward" && !this.el.value) {
          if (this.onBackspace) this.onBackspace();
          return;
        }
        this._flush();
      });
      this.el.addEventListener("keydown", (ev) => {
        if (this.composing) return;
        if (ev.key === "Backspace" && !this.el.value) {
          ev.preventDefault();
          if (this.onBackspace) this.onBackspace();
        } else if (ev.key === "Enter") {
          ev.preventDefault();
          if (this.onEnter) this.onEnter(!!ev.shiftKey);
        }
      });
    }
  }

  _flush() {
    if (!this.el || !this.el.value) return;
    const val = this.el.value;
    this.el.value = "";
    if (val === "\n" && this.onEnter) {
      this.onEnter(false);
    } else if (this.onText) {
      this.onText(val);
    }
  }

  configure(onText, onBackspace, onEnter) {
    this.onText = onText;
    this.onBackspace = onBackspace;
    this.onEnter = onEnter;
  }

  focus(multiline) {
    if (!this.el) return;
    this.el.enterKeyHint = multiline ? "send" : "done";
    this.el.value = "";
    this.el.focus({ preventScroll: true });
  }

  blur() {
    if (!this.el) return;
    this.el.blur();
  }
}

window.__vibenetIme = new VibenetIme();
