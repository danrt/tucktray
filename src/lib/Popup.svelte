<script lang="ts">
  import { onMount, tick } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { api, appName, expiresIn, highlight, message, relativeTime, type Item, type Status } from "./api";

  const PREVIEW_LIMIT = 20_000;

  let query = $state("");
  let items = $state<Item[]>([]);
  let selected = $state(0);
  let fullText = $state<string | null>(null);
  let editing = $state(false);
  let draft = $state("");
  let status = $state<Status | null>(null);
  let error = $state<string | null>(null);
  let now = $state(Date.now());
  /** The selected private item's text is shown. Hidden again when the selection moves. */
  let revealed = $state(false);
  let revealedId: number | null = null;

  let searchEl: HTMLInputElement;
  let editorEl = $state<HTMLTextAreaElement>();
  let rowEls: HTMLElement[] = $state([]);

  const current = $derived(items[selected] ?? null);
  const pinnedCount = $derived(items.filter((i) => i.pinned).length);
  const pasteVerb = $derived(status?.pasteOnSelect === false ? "Copy" : "Paste");
  const showPreview = $derived(status?.showPreview ?? true);
  const keepMinutes = $derived(status?.privateKeepMinutes ?? 0);

  /** Shows or hides the full-text pane; the window resizes to match. */
  function togglePreview() {
    if (!status) return;
    const show = !showPreview;
    status = { ...status, showPreview: show };
    run(() => api.setShowPreview(show));
    searchEl.focus();
  }

  let loadSeq = 0;
  /** Reloads the list. The selection follows the same item when it is still listed. */
  async function load(follow = true) {
    const seq = ++loadSeq;
    const keepId = follow ? items[selected]?.id : undefined;
    try {
      const [list, st] = await Promise.all([api.listItems(query), api.status()]);
      if (seq !== loadSeq) return; // a newer search already answered
      items = list;
      status = st;
      const kept = keepId === undefined ? -1 : items.findIndex((i) => i.id === keepId);
      if (kept >= 0) selected = kept;
      if (selected >= items.length) selected = Math.max(0, items.length - 1);
      now = Date.now();
      await loadPreview();
    } catch (e) {
      error = message(e);
    }
  }

  let previewSeq = 0;
  async function loadPreview() {
    const seq = ++previewSeq;
    const item = items[selected];
    if (!item) {
      fullText = null;
      return;
    }
    if (item.id !== revealedId) revealed = false;
    if (item.private && !revealed) {
      fullText = null; // not even fetched until asked for
      return;
    }
    const text = await api.itemText(item.id).catch(() => null);
    if (seq === previewSeq) fullText = text;
  }

  function toggleReveal() {
    if (!current?.private) return;
    revealed = !revealed;
    revealedId = revealed ? current.id : null;
    loadPreview();
  }

  function move(delta: number) {
    if (!items.length) return;
    selected = Math.min(items.length - 1, Math.max(0, selected + delta));
    loadPreview();
  }

  $effect(() => {
    rowEls[selected]?.scrollIntoView({ block: "nearest" });
  });

  async function run(action: () => Promise<unknown>) {
    error = null;
    try {
      await action();
    } catch (e) {
      error = message(e);
    }
  }

  /** How long "Copied" shows before the popup closes, when nothing is pasted. */
  const COPIED_MS = 650;
  let copied = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;

  async function activate(item: Item | null, paste: boolean) {
    if (!item) return;
    error = null;
    try {
      if (await api.activate(item.id, paste)) return; // pasted; the popup is already gone
      copied = true;
      clearTimeout(copiedTimer);
      copiedTimer = setTimeout(() => {
        copied = false;
        api.hidePopup();
      }, COPIED_MS);
    } catch (e) {
      error = message(e);
    }
  }
  const togglePin = (item: Item | null) =>
    item && run(() => api.setPinned(item.id, !item.pinned));
  const remove = (item: Item | null) => item && run(() => api.remove(item.id));

  async function startEdit() {
    if (!current) return;
    draft = fullText ?? (await api.itemText(current.id));
    editing = true;
    await tick();
    editorEl?.focus();
  }

  async function saveEdit() {
    if (!current) return;
    const id = current.id;
    await run(async () => {
      await api.update(id, draft);
      editing = false;
    });
    await tick();
    searchEl.focus();
  }

  function cancelEdit() {
    editing = false;
    tick().then(() => searchEl.focus());
  }

  function reset() {
    revealed = false;
    revealedId = null;
    clearTimeout(copiedTimer);
    copied = false;
    query = "";
    selected = 0;
    editing = false;
    error = null;
    load(false);
    tick().then(() => searchEl?.focus());
  }

  function onKey(e: KeyboardEvent) {
    const ctrl = e.ctrlKey || e.metaKey;
    if (editing) {
      if (e.key === "Escape") {
        e.preventDefault();
        cancelEdit();
      } else if (e.key === "Enter" && ctrl) {
        e.preventDefault();
        saveEdit();
      }
      return;
    }
    if (ctrl && /^[1-9]$/.test(e.key)) {
      e.preventDefault();
      activate(items[Number(e.key) - 1] ?? null, true);
      return;
    }
    switch (true) {
      case e.key === "ArrowDown":
        e.preventDefault();
        move(1);
        break;
      case e.key === "ArrowUp":
        e.preventDefault();
        move(-1);
        break;
      case e.key === "PageDown":
        e.preventDefault();
        move(8);
        break;
      case e.key === "PageUp":
        e.preventDefault();
        move(-8);
        break;
      case e.key === "Enter":
        e.preventDefault();
        activate(current, !e.shiftKey);
        break;
      case ctrl && e.key.toLowerCase() === "p":
        e.preventDefault();
        togglePin(current);
        break;
      case (ctrl && e.key.toLowerCase() === "e") || e.key === "F2":
        e.preventDefault();
        startEdit();
        break;
      case ctrl && e.key.toLowerCase() === "h":
        e.preventDefault();
        toggleReveal();
        break;
      case ctrl && e.key.toLowerCase() === "i":
        e.preventDefault();
        togglePreview();
        break;
      case ctrl && e.key === ",":
        e.preventDefault();
        api.openSettings();
        break;
      // Delete only acts on the list when it would do nothing in the search box.
      case e.key === "Delete" && searchEl.selectionStart === query.length:
        e.preventDefault();
        remove(current);
        break;
      case e.key === "Escape":
        e.preventDefault();
        if (query) {
          query = "";
          selected = 0;
          load(false);
        } else {
          api.hidePopup();
        }
        break;
    }
  }

  onMount(() => {
    const unlisten = [listen("history-changed", () => load()), listen("popup-shown", reset)];
    reset();
    // Keeps "deleted in …" and the times current while the popup is open.
    const clock = setInterval(() => (now = Date.now()), 15_000);
    return () => {
      clearInterval(clock);
      unlisten.forEach((p) => p.then((f) => f()));
    };
  });

  /** Drags the undecorated popup from its header or footer, but not from controls in them. */
  function drag(e: MouseEvent) {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest("input, button, textarea, a")) return;
    e.preventDefault();
    getCurrentWindow().startDragging();
  }

  /** Splits text into numbered lines with tabs and trailing spaces made visible. */
  function previewLines(text: string) {
    const clipped = text.length > PREVIEW_LIMIT ? text.slice(0, PREVIEW_LIMIT) : text;
    return clipped.split(/\r\n|\r|\n/).map((line) => {
      const trimmed = line.replace(/[ \t]+$/, "");
      return { body: trimmed, trailing: line.slice(trimmed.length) };
    });
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="popup">
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <header onmousedown={drag}>
    <svg class="glass" viewBox="0 0 16 16" aria-hidden="true">
      <circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" stroke-width="1.5" />
      <path d="M10.5 10.5 14 14" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
    </svg>
    <input
      bind:this={searchEl}
      bind:value={query}
      oninput={() => {
        selected = 0;
        load(false);
      }}
      placeholder="Search clipboard history"
      spellcheck="false"
      autocomplete="off"
      aria-label="Search clipboard history"
      aria-controls="history-list"
      disabled={editing}
    />
    {#if status?.paused}
      <button class="paused" onclick={() => run(() => api.setPaused(false))}>
        Recording paused: resume
      </button>
    {:else if status}
      <span class="count">{status.count.toLocaleString()} {status.count === 1 ? "item" : "items"}</span>
    {/if}
    <button
      class="icon"
      class:on={showPreview}
      title={showPreview ? "Hide the full text (Ctrl+I)" : "Show the full text (Ctrl+I)"}
      aria-label="Show the full text"
      aria-pressed={showPreview}
      onclick={togglePreview}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <rect x="1.5" y="3" width="13" height="10" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.2" />
        <path d="M9.5 3v10" stroke="currentColor" stroke-width="1.2" />
        {#if showPreview}<rect x="9.5" y="3" width="5" height="10" rx="0" fill="currentColor" opacity="0.35" />{/if}
      </svg>
    </button>
    <button class="icon" title="Settings (Ctrl+,)" aria-label="Settings" onclick={() => api.openSettings()}>
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path
          d="M8 5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5Zm5.6 3.3.9.7-1.2 2.1-1.1-.4a5 5 0 0 1-1.3.8L10.7 13H8.3l-.2-1.1a5 5 0 0 1-1.3-.8l-1.1.4-1.2-2.1.9-.7a5 5 0 0 1 0-1.6l-.9-.7 1.2-2.1 1.1.4a5 5 0 0 1 1.3-.8L8.3 3h2.4l.2 1.1a5 5 0 0 1 1.3.8l1.1-.4 1.2 2.1-.9.7a5 5 0 0 1 0 1.6Z"
          transform="translate(-1.5 0)"
          fill="none"
          stroke="currentColor"
          stroke-width="1.1"
        />
      </svg>
    </button>
  </header>

  <main class:compact={!showPreview}>
    {#if showPreview || (items.length && !editing)}
    <ul id="history-list" class="list" role="listbox" aria-label="Clipboard history">
      {#each items as item, i (item.id)}
        {#if i === 0 && item.pinned}
          <li class="group" role="presentation">Pinned</li>
        {:else if i === pinnedCount && pinnedCount > 0}
          <li class="group" role="presentation">Recent</li>
        {/if}
        <!-- Keyboard access is handled by the search box (listbox pattern), so rows only need pointer events. -->
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li
          bind:this={rowEls[i]}
          class="row"
          class:selected={i === selected}
          role="option"
          aria-selected={i === selected}
          onclick={() => {
            selected = i;
            loadPreview();
            searchEl.focus();
          }}
          ondblclick={() => activate(item, true)}
        >
          <span class="text">
            {#if item.pinned}<svg class="pin" viewBox="0 0 16 16" aria-label="Pinned"><path d="M10 2 14 6l-2 1-2.5 2.5L9 13 3 7l3.5-.5L9 4l1-2ZM5 11l-3 3" fill="currentColor" stroke="currentColor" stroke-width="1" stroke-linejoin="round" /></svg>{/if}
            {#if item.private}
              {@render lock()}<span class="masked" aria-label="Private item">••••••••</span>
            {:else}
              {#each highlight(item.preview, query) as seg}{#if seg.hit}<mark>{seg.text}</mark>{:else}{seg.text}{/if}{/each}
            {/if}
          </span>
          <span class="meta">
            {#if i < 9}<kbd class="quick">Ctrl {i + 1}</kbd>{/if}
            {#if appName(item.source)}<span>{appName(item.source)}</span>{/if}
            {#if expiresIn(item, keepMinutes, now)}
              <span class="expires" title="Private items are deleted after {keepMinutes} min unless pinned">deleted {expiresIn(item, keepMinutes, now)}</span>
            {:else}
              <span>{relativeTime(item.lastUsedAt, now)}</span>
            {/if}
          </span>
        </li>
      {/each}
    </ul>
    {/if}

    {#if showPreview || editing || !items.length}
    <section class="preview" aria-label="Selected item">
      {#if !items.length}
        <div class="empty">
          {#if query}
            <p>No items contain “{query}”.</p>
            <p class="hint">Press <kbd>Esc</kbd> to clear the search.</p>
          {:else}
            <p>Nothing copied yet.</p>
            <p class="hint">Copy any text and it will appear here. Reopen this list with <kbd>{status?.shortcut ?? "your shortcut"}</kbd>.</p>
          {/if}
        </div>
      {:else if editing}
        <textarea
          bind:this={editorEl}
          bind:value={draft}
          class="editor"
          spellcheck="false"
          aria-label="Edit item text"
        ></textarea>
        <div class="edit-bar">
          <span><kbd>Ctrl</kbd> <kbd>Enter</kbd> save</span>
          <span><kbd>Esc</kbd> cancel</span>
        </div>
      {:else if current?.private && !revealed}
        <div class="hidden-text">
          <p class="dots" aria-hidden="true">••••••••••••</p>
          <p>{current.source ? `${appName(current.source)} marked this copy as private` : "This copy was marked as private"}, so it is hidden.</p>
          <button onclick={toggleReveal}>Show <kbd>Ctrl</kbd> <kbd>H</kbd></button>
        </div>
        {@render facts(current)}
      {:else if current && fullText !== null}
        <div class="sheet">
          <ol class="lines">
            {#each previewLines(fullText) as line}
              <li><span class="body">{line.body}</span>{#if line.trailing}<span class="ws" title="Trailing whitespace">{line.trailing.replace(/ /g, "·").replace(/\t/g, "→   ")}</span>{/if}</li>
            {/each}
          </ol>
          {#if fullText.length > PREVIEW_LIMIT}
            <p class="clipped">Showing the first {PREVIEW_LIMIT.toLocaleString()} of {fullText.length.toLocaleString()} characters.</p>
          {/if}
        </div>
        {@render facts(current)}
      {/if}
    </section>
    {:else if current}
      {@render facts(current)}
    {/if}
  </main>

  {#snippet lock()}
    <svg class="lock" viewBox="0 0 16 16" aria-hidden="true"><rect x="3.5" y="7" width="9" height="7" rx="1.5" fill="currentColor" /><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" fill="none" stroke="currentColor" stroke-width="1.4" /></svg>
  {/snippet}

  {#snippet facts(item: Item)}
    <div class="facts">
      {#if item.private}
        <span class="private">{@render lock()}Private</span>
        {#if expiresIn(item, keepMinutes, now)}
          <span>deleted {expiresIn(item, keepMinutes, now)} unless pinned</span>
        {/if}
        {#if revealed}<button class="link" onclick={toggleReveal}>Hide</button>{/if}
      {:else}
        <span>{item.chars.toLocaleString()} {item.chars === 1 ? "character" : "characters"}</span>
        {#if item.lines > 1}<span>{item.lines.toLocaleString()} lines</span>{/if}
      {/if}
      {#if item.source}<span>from {appName(item.source)}</span>{/if}
      <span class="actions">
        <button onclick={() => togglePin(item)}>{item.pinned ? "Unpin" : "Pin"}</button>
        <button onclick={startEdit}>Edit</button>
        <button class="danger" onclick={() => remove(item)}>Delete</button>
      </span>
    </div>
  {/snippet}

  <!-- The footer is a drag handle for the undecorated window. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <footer onmousedown={drag}>
    {#if error}
      <span class="error" role="alert">{error}</span>
    {:else if copied}
      <span class="copied" role="status">Copied. Press <kbd>Ctrl</kbd> <kbd>V</kbd> to paste it.</span>
    {:else}
      <span><kbd>Enter</kbd> {pasteVerb.toLowerCase()}</span>
      {#if showPreview && status?.pasteOnSelect !== false}<span><kbd>Shift</kbd> <kbd>Enter</kbd> copy only</span>{/if}
      <span><kbd>Ctrl</kbd> <kbd>P</kbd> pin</span>
      {#if showPreview}
        <span><kbd>Ctrl</kbd> <kbd>E</kbd> edit</span>
        <span><kbd>Del</kbd> delete</span>
      {/if}
      <span><kbd>Ctrl</kbd> <kbd>I</kbd> {showPreview ? "hide" : "show"} text</span>
      <span><kbd>Esc</kbd> close</span>
    {/if}
  </footer>
</div>

<style>
  .popup {
    display: grid;
    grid-template-rows: auto 1fr auto;
    height: 100vh;
    background: var(--bg);
    user-select: none;
  }

  header {
    cursor: grab;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 12px 10px 16px;
    background: var(--surface);
    border-bottom: 1px solid var(--faint);
  }
  .glass {
    width: 16px;
    height: 16px;
    color: var(--muted);
    flex: none;
  }
  header input {
    cursor: text;
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    font: 17px/1.3 var(--ui-display);
    outline: none;
  }
  header input::placeholder {
    color: var(--muted);
  }
  .count {
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
  }
  .paused {
    border: 0;
    border-radius: 999px;
    padding: 2px 10px;
    background: var(--accent-soft);
    color: var(--accent);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .icon {
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--muted);
    cursor: pointer;
  }
  .icon:hover {
    background: var(--bg);
    color: var(--ink);
  }
  .icon.on {
    color: var(--accent);
  }
  .icon svg {
    width: 16px;
    height: 16px;
  }

  main {
    display: grid;
    grid-template-columns: 54% 46%;
    min-height: 0;
  }

  main.compact {
    grid-template-columns: 1fr;
    grid-template-rows: 1fr auto;
  }
  main.compact .list {
    border-right: 0;
  }
  main.compact .facts {
    background: var(--surface);
  }

  .list {
    margin: 0;
    padding: 4px 0;
    list-style: none;
    overflow-y: auto;
    border-right: 1px solid var(--faint);
  }
  .group {
    padding: 8px 16px 2px;
    color: var(--muted);
    font-size: 12px;
    font-weight: 600;
  }
  .row {
    display: flex;
    align-items: baseline;
    gap: 10px;
    padding: 6px 12px 6px 13px;
    border-left: 3px solid transparent;
    cursor: default;
  }
  .row:hover {
    background: color-mix(in srgb, var(--surface) 60%, transparent);
  }
  .row.selected {
    background: var(--accent-soft);
    border-left-color: var(--accent);
  }
  .text {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .pin {
    width: 12px;
    height: 12px;
    margin-right: 6px;
    color: var(--accent);
    vertical-align: -1px;
  }
  .lock {
    width: 11px;
    height: 11px;
    margin-right: 6px;
    color: var(--muted);
    vertical-align: -1px;
  }
  .masked {
    color: var(--muted);
    letter-spacing: 1px;
  }
  .expires {
    color: var(--accent);
  }
  .hidden-text {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 6px;
    padding: 20px;
    text-align: center;
    color: var(--muted);
    font-size: 13px;
  }
  .hidden-text p {
    margin: 0;
    max-width: 260px;
  }
  .hidden-text .dots {
    font-size: 22px;
    letter-spacing: 3px;
  }
  .hidden-text button {
    margin-top: 6px;
    border: 1px solid var(--faint);
    border-radius: 6px;
    padding: 3px 12px;
    background: var(--bg);
    font-size: 12px;
    cursor: pointer;
  }
  .hidden-text button:hover {
    border-color: var(--muted);
  }
  .private {
    display: inline-flex;
    align-items: center;
    color: var(--ink);
  }
  .link {
    border: 0;
    padding: 0;
    background: none;
    color: var(--accent);
    font-size: 12px;
    cursor: pointer;
  }
  .meta {
    display: flex;
    gap: 8px;
    flex: none;
    color: var(--muted);
    font-size: 12px;
  }
  .quick {
    display: none;
  }
  .row.selected .quick,
  .row:hover .quick {
    display: inline;
  }

  .preview {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    background: var(--surface);
  }
  .sheet {
    flex: 1;
    overflow: auto;
    padding: 10px 0;
    user-select: text;
  }
  .lines {
    margin: 0;
    padding: 0 14px 0 44px;
    font: 12.5px/1.55 var(--mono);
    counter-reset: line;
    list-style: none;
  }
  .lines li {
    position: relative;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    tab-size: 4;
    min-height: 1.55em;
  }
  .lines li::before {
    counter-increment: line;
    content: counter(line);
    position: absolute;
    left: -40px;
    width: 30px;
    text-align: right;
    color: var(--muted);
    opacity: 0.55;
    user-select: none;
  }
  .ws {
    color: var(--accent);
    opacity: 0.7;
  }
  .clipped {
    margin: 10px 14px 0 44px;
    color: var(--muted);
    font-size: 12px;
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 12px;
    padding: 8px 12px 8px 14px;
    border-top: 1px solid var(--faint);
    color: var(--muted);
    font-size: 12px;
  }
  .actions {
    display: flex;
    gap: 4px;
    margin-left: auto;
  }
  .actions button {
    border: 1px solid var(--faint);
    border-radius: 5px;
    padding: 1px 9px;
    background: var(--bg);
    font-size: 12px;
    cursor: pointer;
  }
  .actions button:hover {
    border-color: var(--muted);
  }
  .actions .danger {
    color: var(--danger);
  }

  .editor {
    flex: 1;
    margin: 0;
    padding: 10px 14px;
    border: 0;
    resize: none;
    background: var(--surface);
    font: 12.5px/1.55 var(--mono);
    outline: none;
    tab-size: 4;
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .edit-bar {
    display: flex;
    gap: 14px;
    padding: 8px 14px;
    border-top: 1px solid var(--faint);
    color: var(--muted);
    font-size: 12px;
  }

  .empty {
    margin: auto;
    max-width: 280px;
    text-align: center;
  }
  .empty p {
    margin: 0 0 6px;
  }
  .empty .hint {
    color: var(--muted);
    font-size: 13px;
  }

  footer {
    cursor: grab;
    display: flex;
    gap: 16px;
    padding: 7px 16px;
    border-top: 1px solid var(--faint);
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
    overflow: hidden;
  }
  .error {
    color: var(--danger);
    white-space: normal;
  }
  .copied {
    color: var(--accent);
    font-weight: 600;
  }
</style>
