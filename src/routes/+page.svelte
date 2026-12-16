<script lang="ts">
  import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
  import Popup from "$lib/Popup.svelte";
  import SettingsView from "$lib/Settings.svelte";
  import "../app.css";

  // Both windows load the same page; the window label picks the view.
  const label = getCurrentWebviewWindow().label;
</script>

{#if label === "settings"}
  <SettingsView />
{:else}
  <Popup />
{/if}
