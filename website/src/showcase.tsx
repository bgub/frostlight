import { useState } from "@bgub/fig";
import { on } from "@bgub/fig-dom";
import { DEMO_VIDEO, SCREENSHOTS } from "./media.ts";

function ScenePreview({ active }: { active: string }) {
  if (active === "remote-unlock") {
    return (
      <div class="scene-stage scene-unlock" aria-hidden="true">
        <div class="stage-topbar">
          <span class="stage-pill">Mac Desktop · 2880×1864 @2×</span>
          <span class="stage-pill stage-pill-accent">
            Screen Sharing channel active
          </span>
        </div>
        <div class="unlock-grid">
          <div class="tcc-sheet">
            <div class="tcc-icon">
              <svg
                width="26"
                height="26"
                viewBox="0 0 24 24"
                fill="none"
                stroke="#8fd3ff"
                stroke-width="1.8"
              >
                <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
              </svg>
            </div>
            <strong>“App” would like to access files in Documents.</strong>
            <p>
              Clicks route through <code>unlock-&lt;id&gt;.sock</code> as
              encrypted RFB PointerEvents.
            </p>
            <div class="tcc-actions">
              <span class="tcc-btn">Don’t Allow</span>
              <span class="tcc-btn tcc-btn-primary">Allow</span>
            </div>
          </div>
          <div class="pipe-trace">
            <div>
              <span class="pipe-tag">SSH</span> -W 127.0.0.1:5900
            </div>
            <div>
              <span class="pipe-tag">AUTH</span> Apple SRP-6a (4096-bit)
            </div>
            <div>
              <span class="pipe-tag">DISP</span> 0x1d HiDPI virtual display
            </div>
            <div>
              <span class="pipe-tag">CLICK</span> AES-128-CBC RFB type 5
            </div>
          </div>
        </div>
      </div>
    );
  }

  if (active === "launcher") {
    return (
      <div class="scene-stage scene-launcher" aria-hidden="true">
        <div class="launcher-modal">
          <div class="launcher-input">
            <span class="launcher-dot" />
            <span>Search Mac apps and open windows…</span>
            <kbd>Ctrl+P</kbd>
          </div>
          <div class="launcher-row launcher-row-active">
            <span class="app-badge app-blue">M</span>
            <div>
              <strong>Messages</strong>
              <small>mac-mini · 1 open window · pinned</small>
            </div>
            <span class="row-hint">Enter</span>
          </div>
          <div class="launcher-row">
            <span class="app-badge app-indigo">X</span>
            <div>
              <strong>Xcode</strong>
              <small>mac-mini · launch on frostlight Stage</small>
            </div>
            <span class="row-hint">Pin</span>
          </div>
          <div class="launcher-row">
            <span class="app-badge app-slate">D</span>
            <div>
              <strong>Mac (Desktop)</strong>
              <small>mac-mini · QUIC · 60 fps</small>
            </div>
            <span class="row-hint">Desktop</span>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div class="scene-stage scene-mirror" aria-hidden="true">
      <div class="wayland-bar">
        <span>Hyprland · workspace 2</span>
        <span>QUIC · H.264 VA-API · 48 kHz Opus</span>
      </div>
      <div class="tile-grid">
        <div class="tile tile-linux">
          <div class="tile-head">ghostty — ~/code/frostlight</div>
          <pre class="tile-term">
            {"$ frostlight doctor studio\n"}
            {"✓ H.264 decoder ready (VA-API)\n"}
            {"✓ SSH verified · Screen Recording OK\n"}
            {"✓ Accessibility OK · QUIC ready"}
          </pre>
        </div>
        <div class="tile tile-mac">
          <div class="tile-head tile-head-mac">
            <span class="mac-dots">
              <i />
              <i />
              <i />
            </span>
            <span>Messages — mac-mini</span>
            <span class="stage-tag">frostlight Stage</span>
          </div>
          <div class="mac-body">
            <div class="msg msg-in">Resized cleanly to my Wayland tile.</div>
            <div class="msg msg-out">
              Even Quick Look previews pop out as floating companions.
            </div>
          </div>
          <div class="frost-pill">
            <span>🔇</span>
            <span>⌨</span>
            <span>⤢</span>
          </div>
        </div>
      </div>
    </div>
  );
}

export function Showcase() {
  const [active, setActive] = useState(SCREENSHOTS[0].id);
  const current =
    SCREENSHOTS.find((item) => item.id === active) ?? SCREENSHOTS[0];

  return (
    <section class="showcase" aria-labelledby="demo">
      <div class="showcase-head">
        <div>
          <h2 id="demo">Demo &amp; previews</h2>
          <p class="showcase-sub">{DEMO_VIDEO.caption}</p>
        </div>
        <div class="showcase-tabs" role="tablist" aria-label="Preview views">
          {SCREENSHOTS.map((item) => (
            <button
              key={item.id}
              type="button"
              role="tab"
              aria-selected={active === item.id ? "true" : "false"}
              class={active === item.id ? "tab active" : "tab"}
              mix={on("click", () => setActive(item.id))}
            >
              {item.title}
            </button>
          ))}
        </div>
      </div>

      <div class="media-frame">
        {DEMO_VIDEO.src ? (
          <video
            src={DEMO_VIDEO.src}
            poster={DEMO_VIDEO.poster}
            controls
            playsinline
          />
        ) : current.src ? (
          <img src={current.src} alt={current.title} />
        ) : (
          <ScenePreview active={current.id} />
        )}
      </div>

      <div class="shot-grid">
        {SCREENSHOTS.map((item) => (
          <button
            key={item.id}
            type="button"
            class={active === item.id ? "shot-card active" : "shot-card"}
            mix={on("click", () => setActive(item.id))}
          >
            <div class="shot-card-top">
              <strong>{item.title}</strong>
              <span class="shot-badge">{item.badge}</span>
            </div>
            <p>{item.caption}</p>
          </button>
        ))}
      </div>
    </section>
  );
}
