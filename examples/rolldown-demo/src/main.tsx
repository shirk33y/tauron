import "./style.css";

import logoUrl from "./assets/logo.svg";
import appData from "./data.json";

function App() {
  const info = (
    <div class="panel">
      <div class="header">
        <div class="header-left">
          <div class="logo">
            <img src={logoUrl} alt="logo" />
          </div>
          <div class="title">
            <h1>Tauron + Rolldown (config-less demo)</h1>
            <p>
              Edit <code>examples/rolldown-demo/src/main.tsx</code> and save to reload
            </p>
          </div>
        </div>
        <div style={{ display: "flex", gap: "8px" }}>
          <button class="btn" onClick={() => copy(logoUrl)}>Copy imported SVG URL</button>
          <button class="btn" onClick={() => void showLazy()}>Dynamic import</button>
        </div>
      </div>

      <div class="content">
        <div class="card">
          <h2>Bundled features</h2>
          <p>
            This example uses TSX, CSS bundling, JS asset imports, CSS url() assets, and copy-only
            static files.
          </p>

          <div class="row">
            <button class="btn" onClick={() => void loadStaticTxt()}>Fetch /static/hello.txt</button>
            <button class="btn" onClick={() => void loadStaticJson()}>Fetch /static/static.json</button>
          </div>

          <div id="output" class="kv" style={{ marginTop: "12px" }} />
        </div>

        <div class="card">
          <h2>Imported JSON</h2>
          <div class="kv">{JSON.stringify(appData, null, 2)}</div>
        </div>
      </div>

      <div class="footer">
        Output files are written into <code>.tauron/dev/</code> as <code>bundle.js</code>,
        <code>bundle.css</code> and <code>assets/</code>.
      </div>
    </div>
  ) as HTMLElement;

  return info;
}

function setOutput(text: string) {
  const el = document.getElementById("output");
  if (el) el.textContent = text;
}

function copy(text: string) {
  try {
    void navigator.clipboard.writeText(text);
    setOutput(`Copied to clipboard:\n${text}`);
  } catch {
    setOutput(`Clipboard unavailable. Value:\n${text}`);
  }
}

async function showLazy() {
  const mod = await import("./lazy");
  setOutput(mod.lazyMessage());
}

async function loadStaticTxt() {
  const res = await fetch("/static/hello.txt");
  const text = await res.text();
  setOutput(text);
}

async function loadStaticJson() {
  const res = await fetch("/static/static.json");
  const json = await res.json();
  setOutput(JSON.stringify(json, null, 2));
}

const app = document.getElementById("app");
if (!app) {
  throw new Error("missing #app");
}
app.replaceChildren(App());
