<script lang="ts">
  import { onMount } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { api, message, relativeTime, type Settings, type Status, type UpdateInfo } from "./api";

  let saved = $state<Settings | null>(null);
  let form = $state<Settings | null>(null);
  let apps = $state("");
  let terminals = $state("");
  let patterns = $state("");
  let recording = $state(false);
  let notice = $state<{ kind: "ok" | "error"; text: string } | null>(null);
  let count = $state(0);
  let keepPinned = $state(true);
  let confirmClear = $state(false);
  let update = $state<UpdateInfo | null>(null);
  let status = $state<Status | null>(null);
  let copied = $state(false);

  function fill(s: Settings) {
    saved = s;
    form = structuredClone(s);
    apps = s.ignoreApps.join("\n");
    terminals = s.terminalApps.join("\n");
    patterns = s.ignorePatterns.join("\n");
  }

  const lines = (s: string) => s.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);

  const current = $derived(
    form && {
      ...form,
      ignoreApps: lines(apps),
      ignorePatterns: lines(patterns),
      terminalApps: lines(terminals),
    },
  );
  const dirty = $derived(JSON.stringify(current) !== JSON.stringify(saved));

  onMount(() => {
    const unlisten = listen<UpdateInfo>("update-status", (e) => (update = e.payload));
    (async () => {
      fill(await api.getSettings());
      status = await api.status();
      count = status.count;
      update = await api.updateStatus();
    })();
    return () => unlisten.then((f) => f());
  });

  async function copyToggleCommand() {
    if (!status) return;
    try {
      await api.copyText(status.toggleCommand);
      copied = true;
      setTimeout(() => (copied = false), 2000);
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
  }

  async function checkNow() {
    try {
      update = await api.checkForUpdate();
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
  }

  async function installNow() {
    try {
      await api.installUpdate(); // Tucktray closes while the installer runs
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
  }

  async function setDetailedLogging(on: boolean) {
    try {
      await api.setDetailedLogging(on);
      if (status) status.detailedLogging = on;
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
  }

  async function openLogFolder() {
    try {
      await api.openLogFolder();
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
  }

  async function save() {
    if (!current) return;
    try {
      fill(await api.saveSettings(current));
      notice = { kind: "ok", text: "Settings saved." };
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
  }

  const MODIFIERS = new Set(["Control", "Shift", "Alt", "Meta"]);

  function keyName(code: string): string {
    if (code.startsWith("Key")) return code.slice(3);
    if (code.startsWith("Digit")) return code.slice(5);
    return code;
  }

  function record(e: KeyboardEvent) {
    if (!recording && e.key === "Escape") {
      getCurrentWindow().close();
      return;
    }
    if (!recording || !form) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Escape") {
      recording = false;
      return;
    }
    if (MODIFIERS.has(e.key)) return;
    const mods = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", e.metaKey && "Super"].filter(Boolean);
    const isFn = /^F\d{1,2}$/.test(e.code);
    if (!mods.length && !isFn) {
      notice = { kind: "error", text: "Use at least one of Ctrl, Alt, Shift or Win with the key, or a function key." };
      return;
    }
    form.shortcut = [...mods, keyName(e.code)].join("+");
    recording = false;
    notice = null;
  }

  async function clear() {
    if (!confirmClear) {
      confirmClear = true;
      return;
    }
    try {
      await api.clear(keepPinned);
      count = (await api.status()).count;
      notice = { kind: "ok", text: keepPinned ? "History cleared. Pinned items were kept." : "History cleared." };
    } catch (e) {
      notice = { kind: "error", text: message(e) };
    }
    confirmClear = false;
  }
</script>

<svelte:window onkeydown={record} />

{#if form}
  <div class="page">
    <h1>Tucktray settings</h1>
    <p class="lede">Your history stays on this computer, encrypted with a key {status?.platform === "linux" ? "kept in your desktop keyring" : "tied to your Windows account"}. It is never sent anywhere; the only thing Tucktray fetches from the internet is the update check, which you can turn off below.</p>

    {#if status?.firstRun && saved}
      <div class="welcome" role="note">
        <p class="welcome-title">Tucktray is running</p>
        {#if status.appShortcuts}
          <p>Press {#each saved.shortcut.split("+") as key, i}{#if i}&nbsp;{/if}<kbd>{key}</kbd>{/each} anywhere to open your clipboard history. Closing this window keeps Tucktray in the tray.</p>
        {:else}
          <p>Bind the command below to a key to open your clipboard history. Closing this window keeps Tucktray in the tray.</p>
        {/if}
      </div>
    {/if}

    <section>
      <h2>Opening the history</h2>
      {#if status && !status.appShortcuts}
        <div class="field stacked">
          <div>
            <span class="label">Shortcut</span>
            <p class="help">This desktop doesn't let apps set their own shortcut. In your system's keyboard settings, add a custom shortcut that runs this command:</p>
          </div>
          <div class="command">
            <code>{status.toggleCommand}</code>
            <button onclick={copyToggleCommand} aria-live="polite">{copied ? "Copied" : "Copy"}</button>
          </div>
        </div>
      {:else}
        <div class="field">
          <div>
            <span class="label">Shortcut</span>
            <p class="help">Press this anywhere to open the history.</p>
          </div>
          <button class="shortcut" class:recording onclick={() => (recording = !recording)} aria-live="polite">
            {recording ? "Press the new shortcut…" : form.shortcut.split("+").join(" + ")}
          </button>
        </div>
      {/if}
      {#if status?.canPlaceWindows !== false}
        <fieldset class="field">
          <legend class="label">Open the history</legend>
          <div class="choices">
            <label><input type="radio" bind:group={form.popupPosition} value="cursor" /> Next to the mouse pointer</label>
            <label><input type="radio" bind:group={form.popupPosition} value="last" /> Where I last left it</label>
          </div>
        </fieldset>
      {/if}
      <label class="field">
        <div>
          <span class="label">Show the full text next to the list</span>
          <p class="help">When off, the popup is about half as wide. <kbd>Ctrl</kbd> <kbd>I</kbd> in the popup switches it too.</p>
        </div>
        <input type="checkbox" class="switch" bind:checked={form.showPreview} />
      </label>
      <label class="field">
        <div>
          <span class="label">Paste after choosing an item</span>
          <p class="help">When off, choosing an item only copies it. <kbd>Shift</kbd> <kbd>Enter</kbd> always copies only.</p>
        </div>
        <input type="checkbox" class="switch" bind:checked={form.pasteOnSelect} />
      </label>
      {#if form.pasteOnSelect && status?.pasteKeysPerApp}
        <label class="stack">
          <span class="label">Also paste with <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>V</kbd> into</span>
          <span class="help">Terminals paste with <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>V</kbd>, and Tucktray recognises most of them. Add any it misses here, one app ID per line: the name of the app's <code>.desktop</code> file without the extension.</span>
          <textarea rows="3" spellcheck="false" bind:value={terminals}></textarea>
        </label>
      {:else if form.pasteOnSelect && status?.platform === "linux"}
        <p class="stack help">This desktop doesn't say which app is active, so Tucktray always pastes with <kbd>Ctrl</kbd> <kbd>V</kbd>. For a terminal, choose the item with <kbd>Shift</kbd> <kbd>Enter</kbd> and paste with <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>V</kbd>.</p>
      {/if}
      <label class="field">
        <span class="label">Start Tucktray when I sign in</span>
        <input type="checkbox" class="switch" bind:checked={form.startAtLogin} />
      </label>
    </section>

    <section>
      <h2>What to keep</h2>
      <label class="field">
        <div>
          <span class="label">Items to keep</span>
          <p class="help">The oldest unpinned items are removed beyond this number. Pinned items are always kept.</p>
        </div>
        <input type="number" min="10" max="100000" step="10" bind:value={form.maxItems} />
      </label>
      <label class="field">
        <div>
          <span class="label">Remove items unused for</span>
          <p class="help">In days. Use 0 to keep items until the limit above is reached.</p>
        </div>
        <input type="number" min="0" max="3650" bind:value={form.maxAgeDays} />
      </label>
      <label class="field">
        <div>
          <span class="label">Largest item to record</span>
          <p class="help">In KB. Larger copies are ignored.</p>
        </div>
        <input type="number" min="1" max="10240" bind:value={form.maxTextKb} />
      </label>
    </section>

    <section>
      <h2>Privacy</h2>
      <label class="field">
        <div>
          <span class="label">Record copies that apps mark as private</span>
          {#if status?.knowsCopySource === false}
            <p class="help">Some password managers, such as KeePassXC, mark copied passwords as private. When off, those copies are skipped.</p>
          {:else}
            <p class="help">Password managers mark copied passwords as private. When off, those copies are skipped. Apps listed below are skipped either way.</p>
          {/if}
        </div>
        <input type="checkbox" class="switch" bind:checked={form.recordPrivate} />
      </label>
      {#if form.recordPrivate}
        <label class="field">
          <div>
            <span class="label">Delete private copies after</span>
            <p class="help">Counted from the last time you copied or used one. Pinned items are kept. In the list they stay hidden until you show them.</p>
          </div>
          <select bind:value={form.privateKeepMinutes}>
            <option value={1}>1 minute</option>
            <option value={5}>5 minutes</option>
            <option value={15}>15 minutes</option>
            <option value={60}>1 hour</option>
            <option value={480}>8 hours</option>
            <option value={1440}>1 day</option>
            <option value={10080}>1 week</option>
            <option value={0}>Keep like other items</option>
          </select>
        </label>
      {/if}
      {#if status?.knowsCopySource === false}
        <p class="stack help">This desktop doesn't tell apps which program made a copy, so copies can't be skipped by app. To keep something out, add a pattern below or pause recording from the tray menu.</p>
      {:else}
        <label class="stack">
          <span class="label">Never record copies from these apps</span>
          <span class="help">One program file name per line, for example <code>KeePassXC.exe</code>.</span>
          <textarea rows="5" spellcheck="false" bind:value={apps}></textarea>
        </label>
      {/if}
      <label class="stack">
        <span class="label">Never record text matching</span>
        <span class="help">One regular expression per line, for example <code>^sk-[A-Za-z0-9]{"{"}20,{"}"}$</code> for API keys.</span>
        <textarea rows="4" spellcheck="false" bind:value={patterns}></textarea>
      </label>
    </section>

    <section>
      <h2>Updates</h2>
      <label class="field">
        <div>
          <span class="label">Check for updates automatically</span>
          <p class="help">Looks for a new version on GitHub every few hours. Installing always asks first, and every update is signature-checked.</p>
        </div>
        <input type="checkbox" class="switch" bind:checked={form.autoUpdate} />
      </label>
      {#if update}
        <div class="field">
          <div>
            {#if update.installing}
              <p class="help">Downloading Tucktray {update.available}… It will close and restart when the installer runs.</p>
            {:else if update.available}
              <span class="label">Tucktray {update.available} is available</span>
              <p class="help">You have {update.current}.{#if update.notes} {update.notes.split("\n")[0]}{/if}</p>
            {:else if update.checking}
              <p class="help">Checking for updates…</p>
            {:else}
              <p class="help">
                You have Tucktray {update.current}{#if update.lastChecked}, checked {relativeTime(update.lastChecked, Date.now())}{/if}.
                {#if update.error}<br /><span class="error-text">{update.error}</span>{/if}
              </p>
            {/if}
          </div>
          {#if update.available && !update.installing}
            <button class="primary" onclick={installNow}>Install and restart</button>
          {:else if !update.installing}
            <button onclick={checkNow} disabled={update.checking}>Check now</button>
          {/if}
        </div>
      {/if}
    </section>

    {#if status}
      <section>
        <h2>Troubleshooting</h2>
        <label class="field">
          <div>
            <span class="label">Detailed logging</span>
            <p class="help">Also logs each copy, paste and popup step, to track down a problem. The log never contains copied text. Turns off when Tucktray restarts.</p>
          </div>
          <input type="checkbox" class="switch" checked={status.detailedLogging} onchange={(e) => setDetailedLogging(e.currentTarget.checked)} />
        </label>
        <div class="field">
          <p class="help">Tucktray keeps a log on this computer. If you report a problem, you can attach it.</p>
          <button onclick={openLogFolder}>Open log folder</button>
        </div>
      </section>
    {/if}

    <section>
      <h2>Clear history</h2>
      <div class="field">
        <div>
          <p class="help">{count.toLocaleString()} {count === 1 ? "item is" : "items are"} stored. Clearing removes them from disk permanently.</p>
          <label class="check"><input type="checkbox" bind:checked={keepPinned} /> Keep pinned items</label>
        </div>
        <button class="danger" onclick={clear} onblur={() => (confirmClear = false)}>
          {confirmClear ? "Click again to clear" : "Clear history"}
        </button>
      </div>
    </section>

    <div class="bar">
      {#if notice}
        <span class={notice.kind} role={notice.kind === "error" ? "alert" : "status"}>{notice.text}</span>
      {/if}
      <button class="ghost" disabled={!dirty} onclick={() => saved && fill(saved)}>Discard changes</button>
      <button class="primary" disabled={!dirty} onclick={save}>Save changes</button>
    </div>
  </div>
{/if}

<style>
  .page {
    max-width: 620px;
    margin: 0 auto;
    padding: 24px 28px 88px;
  }
  h1 {
    margin: 0 0 6px;
    font: 600 24px/1.2 var(--ui-display);
  }
  .lede {
    margin: 0 0 20px;
    color: var(--muted);
    max-width: 60ch;
  }
  .welcome {
    margin: 0 0 20px;
    padding: 12px 16px;
    border-left: 3px solid var(--accent);
    border-radius: 6px;
    background: var(--accent-soft);
  }
  .welcome p {
    margin: 0;
    max-width: 60ch;
  }
  .welcome .welcome-title {
    margin-bottom: 4px;
    font-weight: 600;
  }
  section {
    padding: 4px 18px;
    margin-bottom: 14px;
    background: var(--surface);
    border: 1px solid var(--faint);
    border-radius: 8px;
  }
  h2 {
    margin: 12px 0 2px;
    font: 600 15px/1.3 var(--ui-display);
  }
  .field {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 20px;
    padding: 12px 0;
    border-bottom: 1px solid var(--faint);
  }
  .field:last-child {
    border-bottom: 0;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 12px 0;
  }
  .label {
    font-weight: 500;
  }
  .help {
    margin: 2px 0 0;
    color: var(--muted);
    font-size: 13px;
  }
  .help.block {
    margin: 8px 0 0;
  }
  code {
    font: 12px var(--mono);
  }
  input[type="number"] {
    width: 96px;
    padding: 4px 8px;
    border: 1px solid var(--faint);
    border-radius: 5px;
    background: var(--bg);
    text-align: right;
  }
  select {
    padding: 4px 8px;
    border: 1px solid var(--faint);
    border-radius: 5px;
    background: var(--bg);
    color: inherit;
    font: inherit;
  }
  textarea {
    margin-top: 4px;
    padding: 8px 10px;
    border: 1px solid var(--faint);
    border-radius: 5px;
    background: var(--bg);
    font: 13px/1.5 var(--mono);
    resize: vertical;
  }
  .switch {
    appearance: none;
    flex: none;
    width: 40px;
    height: 20px;
    margin: 0;
    border: 1px solid var(--muted);
    border-radius: 999px;
    background: transparent;
    position: relative;
    cursor: pointer;
    transition: background 0.15s;
  }
  .switch::after {
    content: "";
    position: absolute;
    top: 3px;
    left: 3px;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    background: var(--muted);
    transition: transform 0.15s;
  }
  .switch:checked {
    background: var(--accent);
    border-color: var(--accent);
  }
  .switch:checked::after {
    background: var(--surface);
    transform: translateX(20px);
  }
  fieldset.field {
    margin: 0;
    border: 0;
    border-bottom: 1px solid var(--faint);
    padding: 12px 0;
  }
  fieldset legend {
    float: left;
    padding: 0;
  }
  .choices {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
  }
  .choices label {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .choices input {
    accent-color: var(--accent);
    margin: 0;
  }
  .check {
    display: inline-flex;
    gap: 6px;
    margin-top: 8px;
    font-size: 13px;
  }
  button {
    border-radius: 6px;
    padding: 6px 14px;
    cursor: pointer;
    border: 1px solid var(--faint);
    background: var(--bg);
    white-space: nowrap;
  }
  button:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .shortcut {
    min-width: 170px;
    font-weight: 600;
  }
  .field.stacked {
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
  }
  .command {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .command code {
    flex: 1;
    padding: 6px 8px;
    overflow-x: auto;
    white-space: nowrap;
    user-select: all;
  }
  .shortcut.recording {
    border-color: var(--accent);
    color: var(--accent);
    background: var(--accent-soft);
  }
  .danger {
    color: var(--danger);
  }
  .bar {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    padding: 12px 28px;
    background: var(--surface);
    border-top: 1px solid var(--faint);
  }
  .bar > span {
    margin-right: auto;
    font-size: 13px;
  }
  .bar .ok {
    color: var(--accent);
  }
  .bar .error {
    color: var(--danger);
  }
  .error-text {
    color: var(--danger);
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--surface);
    font-weight: 600;
  }
  .ghost {
    background: transparent;
  }
</style>
