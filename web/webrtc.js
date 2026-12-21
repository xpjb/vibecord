// P2P WebRTC voice + screen-share livestream mesh for Vibenet WASM client.
// Signaling rides over Vibenet's authenticated /ws via ClientFrame::RtcSignal.

class VibenetRtc {
  constructor() {
    this.selfDeviceId = "";
    this.iceServers = [{ urls: ["stun:stun.l.google.com:19302"] }];
    this.sendSignal = null;
    this.onStreamChanged = null;
    this.localAudio = null;
    this.screenStream = null;
    this.muted = false;
    this.deafened = false;
    this.peers = new Map(); // deviceId -> { pc, audioEl, videoEl, makingOffer }
    this.stageEl = document.getElementById("stream-stage");
    this.videoHost = document.getElementById("stream-videos");
  }

  configure(selfDeviceId, iceServersJson, sendSignal, onStreamChanged) {
    this.selfDeviceId = selfDeviceId || "";
    try {
      const parsed = JSON.parse(iceServersJson);
      if (Array.isArray(parsed) && parsed.length > 0) {
        this.iceServers = parsed;
      }
    } catch {}
    this.sendSignal = sendSignal;
    this.onStreamChanged = onStreamChanged;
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
      if (this.onStreamChanged) this.onStreamChanged(true);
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
