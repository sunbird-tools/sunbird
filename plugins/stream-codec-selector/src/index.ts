const VIDEO_OPTIONS = [
  { value: "auto", label: "Auto (Discord Default)" },
  { value: "AV1", label: "AV1" },
  { value: "H265", label: "HEVC (H.265)" },
  { value: "H264", label: "H.264 (AVC)" },
  { value: "VP9", label: "VP9" },
  { value: "VP8", label: "VP8" },
] as const;

const FALLBACK_VIDEO_OPTIONS = [
  { value: "none", label: "None (Strict)" },
  { value: "H265", label: "HEVC (H.265)" },
  { value: "H264", label: "H.264 (AVC)" },
  { value: "VP9", label: "VP9" },
  { value: "VP8", label: "VP8" },
  { value: "AV1", label: "AV1" },
] as const;

const AUDIO_OPTIONS = [
  { value: "auto", label: "Auto (Discord Default)" },
  { value: "opus", label: "Opus" },
  { value: "G722", label: "G.722" },
] as const;

const settings = phoenix.settings.define({
  videoCodec: {
    type: "select",
    title: "Preferred Video Codec",
    description: "Primary video codec for Go Live, screen share, and camera streams.",
    options: VIDEO_OPTIONS,
    default: "auto",
  },
  fallbackVideoCodec: {
    type: "select",
    title: "Fallback Video Codec",
    description: "Secondary video codec kept if the primary codec cannot be used.",
    options: FALLBACK_VIDEO_OPTIONS,
    default: "none",
  },
  audioCodec: {
    type: "select",
    title: "Preferred Audio Codec",
    description: "Target audio codec for voice and stream negotiation.",
    options: AUDIO_OPTIONS,
    default: "auto",
  },
  forceCodec: {
    type: "switch",
    title: "Force Preferred Codecs",
    description: "Strip non-matching codecs in OP 1 SelectProtocol (keeps your fallback if set).",
    default: true,
  },
});

function reorderType(
  entries: Phoenix.VoiceCodecEntry[],
  mediaType: "video" | "audio",
  targets: string[],
  force: boolean
): boolean {
  if (targets.length === 0) return false;
  const lowers = targets.map((t) => t.toLowerCase());
  const canUse = (e: Phoenix.VoiceCodecEntry) =>
    e.type === mediaType && (mediaType !== "video" || e.encode !== false);

  const hasMatch = entries.some(
    (e) => canUse(e) && lowers.includes(e.name.toLowerCase())
  );
  if (!hasMatch) return false;

  const rankOf = (e: Phoenix.VoiceCodecEntry) => {
    if (mediaType === "video" && e.encode === false) return lowers.length;
    const idx = lowers.indexOf(e.name.toLowerCase());
    return idx === -1 ? lowers.length : idx;
  };

  const other = entries.filter((e) => e.type !== mediaType);
  let typed = entries.filter((e) => e.type === mediaType).sort((a, b) => rankOf(a) - rankOf(b));

  if (force) {
    typed = typed.filter((e) => {
      const name = e.name.toLowerCase();
      return (mediaType === "video" && name === "rtx") || (canUse(e) && lowers.includes(name));
    });
  }

  let priority = 1000;
  typed = typed.map((e) => ({ ...e, priority: (priority += 1000) - 1000 }));
  entries.splice(0, entries.length, ...other, ...typed);
  return true;
}

const off = phoenix.voiceGateway.onSend(1, (payload) => {
  if (!Array.isArray(payload?.codecs)) return;

  const videoTargets: string[] = [];
  if (settings.videoCodec !== "auto") {
    videoTargets.push(settings.videoCodec);
    if (
      settings.fallbackVideoCodec !== "none" &&
      settings.fallbackVideoCodec !== settings.videoCodec
    ) {
      videoTargets.push(settings.fallbackVideoCodec);
    }
  }
  const audioTargets = settings.audioCodec !== "auto" ? [settings.audioCodec] : [];
  if (videoTargets.length === 0 && audioTargets.length === 0) return;

  const codecs = payload.codecs.slice();
  const force = Boolean(settings.forceCodec);
  const videoChanged = reorderType(codecs, "video", videoTargets, force);
  const audioChanged = reorderType(codecs, "audio", audioTargets, force);
  if (!videoChanged && !audioChanged) return;

  phoenix.log.info(
    `[StreamCodecSelector] Patched OP 1 (video=${videoTargets.join("->") || "auto"}, audio=${audioTargets[0] ?? "auto"}, force=${force})`
  );
  return { ...payload, codecs };
});

phoenix.onUnload(off);
