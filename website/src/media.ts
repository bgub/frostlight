// Drop a hosted URL (or /media/demo.mp4) here when ready to swap the
// interactive preview for a recorded demo video and screenshots.
export const DEMO_VIDEO: {
  src?: string;
  poster?: string;
  caption: string;
} = {
  caption:
    "Per-window Mac apps tiled on Hyprland over SSH-bootstrapped QUIC, plus remote unlock and TCC dialog clicks over Screen Sharing.",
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
