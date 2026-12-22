import { invoke } from "@tauri-apps/api/core";

export interface Item {
  id: number;
  /** Empty for private items, which are shown masked. */
  preview: string;
  pinned: boolean;
  /** Marked private by the app that copied it (usually a password). */
  private: boolean;
  source: string | null;
  createdAt: number;
  lastUsedAt: number;
  chars: number;
  lines: number;
}

export interface Settings {
  shortcut: string;
  pasteOnSelect: boolean;
  maxItems: number;
  maxAgeDays: number;
  maxTextKb: number;
  ignoreApps: string[];
  ignorePatterns: string[];
  recordPrivate: boolean;
  /** Minutes an unpinned private item is kept after its last use; 0 = like any item. */
  privateKeepMinutes: number;
  startAtLogin: boolean;
  popupPosition: "cursor" | "last";
  showPreview: boolean;
  autoUpdate: boolean;
  terminalApps: string[];
}

export interface UpdateInfo {
  current: string;
  available: string | null;
  notes: string | null;
  checking: boolean;
  installing: boolean;
  error: string | null;
  lastChecked: number | null;
}

export interface Status {
  paused: boolean;
  count: number;
  shortcut: string;
  pasteOnSelect: boolean;
  showPreview: boolean;
  /** False where apps cannot register a shortcut (Wayland): the user binds `toggleCommand` instead. */
  appShortcuts: boolean;
  toggleCommand: string;
  /** False where the compositor places windows (Wayland): popup position can't be chosen. */
  canPlaceWindows: boolean;
  /** False where the app behind a copy is unknown (Wayland): ignoring apps by name does nothing. */
  knowsCopySource: boolean;
  pasteKeysPerApp: boolean;
  platform: "windows" | "linux";
  /** True during the first session after install: Settings shows a welcome. */
  firstRun: boolean;
  /** Debug lines are being logged, until Tucktray restarts. */
  detailedLogging: boolean;
  privateKeepMinutes: number;
}

export const api = {
  listItems: (query: string) => invoke<Item[]>("list_items", { query }),
  itemText: (id: number) => invoke<string>("item_text", { id }),
  /** Resolves to whether the item is pasted; if not, the popup is still open. */
  activate: (id: number, paste: boolean) => invoke<boolean>("activate_item", { id, paste }),
  setPinned: (id: number, pinned: boolean) => invoke<void>("set_pinned", { id, pinned }),
  remove: (id: number) => invoke<void>("delete_item", { id }),
  update: (id: number, text: string) => invoke<void>("update_item", { id, text }),
  clear: (keepPinned: boolean) => invoke<void>("clear_history", { keepPinned }),
  getSettings: () => invoke<Settings>("get_settings"),
  saveSettings: (settings: Settings) => invoke<Settings>("save_settings", { settings }),
  status: () => invoke<Status>("get_status"),
  setPaused: (paused: boolean) => invoke<void>("set_paused", { paused }),
  hidePopup: () => invoke<void>("hide_popup"),
  openSettings: () => invoke<void>("open_settings"),
  copyText: (text: string) => invoke<void>("copy_text", { text }),
  setShowPreview: (show: boolean) => invoke<void>("set_show_preview", { show }),
  updateStatus: () => invoke<UpdateInfo>("update_status"),
  checkForUpdate: () => invoke<UpdateInfo>("check_for_update"),
  installUpdate: () => invoke<void>("install_update"),
  setDetailedLogging: (on: boolean) => invoke<void>("set_detailed_logging", { on }),
  openLogFolder: () => invoke<void>("open_log_folder"),
};

/** Turns any thrown value from `invoke` into a readable message. */
export function message(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}

/** "notepad.exe" → "notepad" */
export function appName(source: string | null): string | null {
  return source ? source.replace(/\.exe$/i, "") : null;
}

/** When an unpinned private item will be deleted, e.g. "in 4 min"; null if it is kept. */
export function expiresIn(item: Item, keepMinutes: number, now = Date.now()): string | null {
  if (!item.private || item.pinned || keepMinutes <= 0) return null;
  const left = item.lastUsedAt + keepMinutes * 60_000 - now;
  if (left < 60_000) return "in under a minute";
  const m = Math.ceil(left / 60_000);
  if (m < 60) return `in ${m} min`;
  const h = Math.round(m / 60);
  return h < 24 ? `in ${h} h` : `in ${Math.round(h / 24)} days`;
}

export function relativeTime(ms: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 45) return "just now";
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 24) return `${h} h ago`;
  const d = Math.round(h / 24);
  if (d === 1) return "yesterday";
  if (d < 7) return `${d} days ago`;
  return new Date(ms).toLocaleDateString(undefined, { day: "numeric", month: "short", year: d > 300 ? "numeric" : undefined });
}

export interface Segment {
  text: string;
  hit: boolean;
}

/** Splits `text` into plain and matching segments for each query word. */
export function highlight(text: string, query: string): Segment[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [{ text, hit: false }];
  const lower = text.toLowerCase();
  const marks = new Array<boolean>(text.length).fill(false);
  // toLowerCase can change length for a few scripts; skip highlighting then.
  if (lower.length !== text.length) return [{ text, hit: false }];
  for (const w of words) {
    let i = lower.indexOf(w);
    while (i !== -1) {
      marks.fill(true, i, i + w.length);
      i = lower.indexOf(w, i + w.length);
    }
  }
  const out: Segment[] = [];
  for (let i = 0; i < text.length; ) {
    let j = i;
    while (j < text.length && marks[j] === marks[i]) j++;
    out.push({ text: text.slice(i, j), hit: marks[i] });
    i = j;
  }
  return out;
}
