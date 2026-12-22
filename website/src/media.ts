// Set `youtubeId` (e.g. "dQw4w9WgXcQ") or `src` (hosted MP4 URL) to show the
// recorded demo video on the homepage instead of the interactive vector preview.
export const DEMO_VIDEO: {
  youtubeId?: string;
  src?: string;
  poster?: string;
  title: string;
  caption: string;
} = {
  youtubeId: "D7_c2Q1395s",
  poster: "https://i.ytimg.com/vi/D7_c2Q1395s/maxres3.jpg",
  title: "Frostlight — Mac apps on Linux and Wayland",
  caption:
    "Stream the full Mac desktop or individual apps like Messages tiled on Wayland, resize seamlessly, paste from Linux, and drag in screenshots.",
};

export interface ScreenshotItem {
  id: string;
  title: string;
  caption: string;
  src?: string;
  badge: string;
}

export const SCREENSHOTS: ScreenshotItem[] = [
  {
    id: "window-mirror",
    title: "Per-window Wayland mirrors",
    caption:
      "Messages, Xcode, or any macOS app runs as its own Wayland window with HiDPI scaling on frostlight Stage, native cursor shapes, and per-app Opus audio.",
    badge: "QUIC · 60 fps",
  },
  {
    id: "remote-unlock",
    title: "Remote unlock & TCC clicks",
    caption:
      "Unlock a locked Mac from Linux over Apple Screen Sharing (SRP-6a + encrypted RFB) and click macOS TCC and Gatekeeper dialogs directly from Desktop mode.",
    badge: "SRP-6a · RFB",
  },
  {
    id: "launcher",
    title: "GPUI app & window palette",
    caption:
      "Fuzzy-search installed Mac apps and live windows, pin favorites into your Linux desktop menu with Ctrl+P, and manage multiple Macs over a single multiplexed SSH connection.",
    badge: "GPUI · Vulkan",
  },
];
