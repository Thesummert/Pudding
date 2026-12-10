<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { ArrowDown, ArrowUp, Eye, EyeOff, File, Folder, LoaderCircle } from '@lucide/svelte';
  import type { SortKey } from './types';
  import { formatDate, formatSize } from './files';

  type Entry = { name: string; location: string; isDir: boolean; size: number | null; modified: number | null };
  type Listing = { location: string; displayPath: string; parent: string | null; entries: Entry[] };
  type Options = {
    title: string;
    appId: string;
    acceptLabel: string;
    mode: 'files' | 'folders' | 'saveFile' | 'saveFiles';
    multiple: boolean;
    initialLocation: string;
    initialName: string;
    initialFilter: number | null;
    filterNames: string[];
    choices: [id: string, label: string, options: [id: string, label: string][], initial: string][];
    places: [label: string, location: string][];
  };

  let options = $state<Options>();
  let listing = $state<Listing>();
  let address = $state('');
  let filename = $state('');
  let filter = $state<number | null>(null);
  let choices = $state<string[]>([]);
  let selected = $state<string[]>([]);
  let anchor: string | undefined;
  let hidden = $state(false);
  let sort = $state<SortKey>('name');
  let descending = $state(false);
  const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
  function entryType(entry: Entry) {
    if (entry.isDir) return '文件夹';
    const dot = entry.name.lastIndexOf('.');
    return dot > 0 && dot < entry.name.length - 1 ? `${entry.name.slice(dot + 1).toUpperCase()} 文件` : '文件';
  }
  function setSort(key: SortKey) {
    if (sort === key) descending = !descending;
    else { sort = key; descending = key === 'modified'; }
  }
  let sortedEntries = $derived.by(() => [...(listing?.entries ?? [])].sort((a, b) => {
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    if (sort === 'modified' || sort === 'size') {
      const av = a[sort], bv = b[sort];
      if (av === null && bv !== null) return 1;
      if (av !== null && bv === null) return -1;
    }
    let order = sort === 'modified' ? (a.modified ?? 0) - (b.modified ?? 0)
      : sort === 'size' ? (a.size ?? 0) - (b.size ?? 0)
      : sort === 'type' ? collator.compare(entryType(a), entryType(b))
      : collator.compare(a.name, b.name);
    order ||= collator.compare(a.name, b.name);
    return descending ? -order : order;
  }));
  let readOnly = $state(false);
  let loading = $state(true);
  let submitting = $state(false);
  let error = $state('');
  let replaceName = $state<string>();
  let loadId = 0;
  let selectionList = $state<HTMLElement>();
  const colorScheme = matchMedia('(prefers-color-scheme: dark)');
  let dark = $state(colorScheme.matches);
  let canConfirm = $derived(!!listing && !loading && !submitting && (
    options?.mode === 'files' ? selected.length > 0 :
    options?.mode === 'saveFile' ? filename.length > 0 : true
  ));

  $effect(() => { void initialize(); });
  $effect(() => {
    const update = (event: MediaQueryListEvent) => { dark = event.matches; };
    colorScheme.addEventListener('change', update);
    return () => colorScheme.removeEventListener('change', update);
  });

  async function initialize() {
    try {
      const result = await invoke<Options>('chooser_options');
      options = result;
      filename = result.initialName;
      filter = result.initialFilter;
      choices = result.choices.map(([, , values, initial]) => values.length
        ? values.some(([id]) => id === initial) ? initial : values[0][0]
        : initial === 'true' ? 'true' : 'false');
      if (!await browse(result.initialLocation)) {
        const fallback = result.places[0]?.[1] ?? 'file:///';
        if (fallback !== result.initialLocation) await browse(fallback);
      }
    } catch (reason) {
      error = String(reason);
      loading = false;
    }
  }

  async function browse(location: string) {
    const id = ++loadId;
    loading = true;
    error = '';
    try {
      const result = await invoke<Listing>('chooser_list', { location, filter, hidden });
      if (id !== loadId) return false;
      listing = result;
      address = result.displayPath;
      selected = [];
      anchor = undefined;
      return true;
    } catch (reason) {
      if (id === loadId) error = String(reason);
      return false;
    } finally {
      if (id === loadId) loading = false;
    }
  }

  function select(entry: Entry, event: MouseEvent) {
    if (options?.mode === 'saveFile' && !entry.isDir) filename = entry.name;
    const selectable = (item: Entry) => options?.mode === 'files' ? !item.isDir : item.isDir;
    const items = sortedEntries;
    if (options?.multiple && event.shiftKey && anchor && selectable(entry)) {
      const first = items.findIndex((item) => item.location === anchor);
      const last = items.indexOf(entry);
      if (first >= 0 && last >= 0) {
        selected = items.slice(Math.min(first, last), Math.max(first, last) + 1)
          .filter(selectable).map((item) => item.location);
        return;
      }
    }

    if (options?.multiple && (event.ctrlKey || event.metaKey) && selectable(entry)) {
      const valid = new Set(items.filter(selectable).map((item) => item.location));
      selected = selected.includes(entry.location)
        ? selected.filter((location) => location !== entry.location)
        : [...selected.filter((location) => valid.has(location)), entry.location];
    } else {
      selected = [entry.location];
    }
    anchor = entry.location;
  }

  function activate(entry: Entry) {
    if (entry.isDir) {
      void browse(entry.location);
    } else {
      selected = [entry.location];
      if (options?.mode === 'saveFile') filename = entry.name;
      void confirm();
    }
  }

  async function confirm(replace = false) {
    if (!listing || !options || !canConfirm) return;
    if (options.mode === 'files' && selected.length === 1) {
      const entry = listing.entries.find((item) => item.location === selected[0]);
      if (entry?.isDir) { await browse(entry.location); return; }
    }
    submitting = true;
    error = '';
    try {
      const location = options.mode === 'saveFiles' ? selected[0] ?? listing.location : listing.location;
      const result = await invoke<{ replaceName: string } | null>('chooser_confirm', {
        selection: { location, selected, filename, filter, choices, replace, readOnly },
      });
      replaceName = result?.replaceName;
    } catch (reason) {
      error = String(reason);
      replaceName = undefined;
    } finally {
      submitting = false;
    }
  }

  async function cancel() {
    try { await invoke('chooser_cancel'); }
    catch (reason) { error = String(reason); }
  }

  function toggleHidden() {
    hidden = !hidden;
    if (listing) void browse(listing.location);
  }

  function handleKey(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      if (replaceName) replaceName = undefined;
      else void cancel();
    }
    if (event.ctrlKey && event.key.toLowerCase() === 'h' && !replaceName) {
      event.preventDefault();
      toggleHidden();
    }
    if (event.ctrlKey && event.key.toLowerCase() === 'l' && !replaceName) {
      event.preventDefault();
      document.querySelector<HTMLInputElement>('.chooser-address input')?.select();
    }
    if (event.ctrlKey && event.key.toLowerCase() === 'a' && options?.multiple &&
      selectionList?.contains(document.activeElement)) {
      event.preventDefault();
      selected = (listing?.entries ?? []).filter((entry) => entry.isDir === (options?.mode === 'folders'))
        .map((entry) => entry.location);
    }
  }

  function entryKey(event: KeyboardEvent, entry: Entry) {
    if (event.key === 'Enter') {
      event.preventDefault();
      activate(entry);
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const button = event.currentTarget as HTMLButtonElement;
      const adjacent = event.key === 'ArrowDown' ? button.nextElementSibling : button.previousElementSibling;
      if (adjacent instanceof HTMLButtonElement) {
        adjacent.focus();
        adjacent.click();
      }
    }
  }
</script>

<svelte:window onkeydown={handleKey} />
<main class="app-shell chooser" data-theme={dark ? 'dark' : 'light'}>
  <header>
    <h1>{options?.title ?? '选择文件'}</h1>
    {#if options?.appId}<span class="request-app" title={options.appId}>{options.appId}</span>{/if}
  </header>

  <div class="chooser-body" inert={!!replaceName}>
    <nav aria-label="常用位置">
      {#each options?.places ?? [] as [label, location] (location)}
        <button class:current={listing?.location === location} onclick={() => browse(location)}><Folder size={17} />{label}</button>
      {/each}
    </nav>
    <section class="chooser-browser" aria-label="浏览文件">
      <div class="chooser-location">
        <button class="icon-button" type="button" aria-label="上一级" title="上一级" disabled={!listing?.parent || loading} onclick={() => listing?.parent && browse(listing.parent)}><ArrowUp size={18} /></button>
        <form class="chooser-address" onsubmit={(event) => { event.preventDefault(); if (address) void browse(address); }}>
          <input aria-label="文件夹路径" bind:value={address} spellcheck="false" />
        </form>
        <button class="icon-button" type="button" aria-label="显示隐藏项目" title="显示隐藏项目 (Ctrl+H)" aria-pressed={hidden} onclick={toggleHidden}>
          {#if hidden}<Eye size={18} />{:else}<EyeOff size={18} />{/if}
        </button>
      </div>
      <div class="chooser-table">
        <div class="chooser-header">
          {#each [['name', '名称'], ['modified', '修改时间'], ['type', '类型'], ['size', '大小']] as [key, label]}
            <button type="button" aria-label={`${label}排序${sort === key ? (descending ? '，当前降序' : '，当前升序') : ''}`} onclick={() => setSort(key as SortKey)}>
              {label}{#if sort === key}{#if descending}<ArrowDown size={13} />{:else}<ArrowUp size={13} />{/if}{/if}
            </button>
          {/each}
        </div>
      <div class="chooser-entries" bind:this={selectionList} aria-label="文件列表" aria-busy={loading}>
        {#if loading}
          <div class="chooser-empty"><LoaderCircle size={18} class="spin" />正在读取…</div>
        {:else if listing?.entries.length}
          {#each sortedEntries as entry (entry.location)}
            <button class:selected={selected.includes(entry.location)} aria-pressed={selected.includes(entry.location)}
              title={entry.name} onclick={(event) => select(entry, event)} ondblclick={() => activate(entry)}
              onkeydown={(event) => entryKey(event, entry)}>
              <span class="entry-name">{#if entry.isDir}<Folder size={18} />{:else}<File size={18} />{/if}<span>{entry.name}</span></span>
              <span>{formatDate(entry.modified)}</span><span>{entryType(entry)}</span><span>{entry.isDir || entry.size === null ? '—' : formatSize(entry.size)}</span>
            </button>
          {/each}
        {:else if listing}
          <div class="chooser-empty">没有可显示的项目</div>
        {/if}
      </div>
      </div>
    </section>
  </div>

  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
  <footer inert={!!replaceName}>
    {#if options?.mode === 'saveFile'}
      <label class="chooser-name">文件名 <input bind:value={filename} onkeydown={(event) => { if (event.key === 'Enter') void confirm(); }} /></label>
    {/if}
    {#if options?.mode === 'files'}
      <label><input type="checkbox" bind:checked={readOnly} />以只读方式打开</label>
    {/if}
    {#each options?.choices ?? [] as [id, label, values], index (id)}
      {#if values.length}
        <label>{label} <select bind:value={choices[index]}>{#each values as [value, text] (value)}<option {value}>{text}</option>{/each}</select></label>
      {:else}
        <label><input type="checkbox" checked={choices[index] === 'true'} onchange={(event) => { choices[index] = String(event.currentTarget.checked); }} /> {label}</label>
      {/if}
    {/each}
    <div class="chooser-actions">
      {#if options?.filterNames.length}
        <select aria-label="文件类型" bind:value={filter} onchange={() => { if (listing) void browse(listing.location); }}>
          {#each options.filterNames as name, index}<option value={index}>{name}</option>{/each}
        </select>
      {/if}
      <button class="button" onclick={cancel}>取消</button>
      <button class="button primary" disabled={!canConfirm} onclick={() => confirm()}>{options?.acceptLabel ?? '打开'}</button>
    </div>
  </footer>

  {#if replaceName}
    <div class="chooser-confirm">
      <div class="replace-dialog" role="alertdialog" aria-modal="true" aria-labelledby="replace-title">
        <h2 id="replace-title">替换同名文件？</h2>
        <p>“{replaceName}”已存在。</p>
        <div class="chooser-actions">
          <button class="button" onclick={() => { replaceName = undefined; }}>返回</button>
          <button class="button primary" disabled={submitting} onclick={() => confirm(true)}>替换</button>
        </div>
      </div>
    </div>
  {/if}
</main>

<style>
  :global(body:has(.chooser)) { min-width: 0; }
  .chooser { gap: 14px; min-height: 0; padding: 20px; }
  header { display: flex; align-items: baseline; justify-content: space-between; gap: 16px; }
  h1 { margin: 0; color: var(--heading); font-size: 21px; overflow-wrap: anywhere; }
  .request-app { color: var(--muted); font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .chooser-body { display: grid; grid-template-columns: 126px minmax(0, 1fr); flex: 1; min-height: 0; gap: 14px; }
  nav { display: flex; flex-direction: column; gap: 4px; min-height: 0; overflow: auto; }
  nav button { display: flex; align-items: center; gap: 9px; text-align: left; padding: 8px 10px; border-radius: 6px; }
  nav button:hover, .chooser-entries button:hover { background: var(--inset); }
  nav button.current, .chooser-entries button.selected { background: var(--inset); color: var(--heading); box-shadow: inset 0 0 0 1px var(--accent); }
  .chooser-browser { display: flex; flex-direction: column; gap: 8px; min-height: 0; min-width: 0; }
  .chooser-location { display: flex; align-items: center; gap: 7px; }
  .chooser-address { flex: 1; min-width: 0; }
  .chooser-address input, .chooser-name input { width: 100%; }
  input:not([type="checkbox"]), select { padding: 7px 9px; border: 1px solid var(--line-strong); border-radius: 6px; background: var(--inset); color: var(--heading); }
  .chooser-table { flex: 1; min-height: 0; overflow: auto; border: 1px solid var(--line-strong); border-radius: 8px; }
  .chooser-header, .chooser-entries button { display: grid; grid-template-columns: minmax(180px, 1fr) 150px 105px 80px; align-items: center; gap: 8px; min-width: 550px; }
  .chooser-header { position: sticky; top: 0; z-index: 1; background: var(--surface); border-bottom: 1px solid var(--line-strong); color: var(--secondary); }
  .chooser-header button { display: flex; align-items: center; gap: 4px; text-align: left; padding: 8px 10px; }
  .chooser-header button:hover { color: var(--accent); }
  .chooser-entries { padding: 5px; }
  .chooser-entries button { width: 100%; text-align: left; padding: 8px 5px; border-radius: 6px; }
  .chooser-entries button > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .entry-name { display: flex; align-items: center; gap: 9px; }
  .entry-name span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .chooser-entries button :global(svg) { flex-shrink: 0; color: var(--accent); }
  .chooser-empty { display: flex; align-items: center; justify-content: center; gap: 8px; padding: 24px; color: var(--muted); }
  .field-error { margin: 0; overflow-wrap: anywhere; }
  footer { display: flex; flex-direction: column; gap: 8px; }
  footer label { display: flex; align-items: center; gap: 8px; }
  .chooser-name { white-space: nowrap; }
  .chooser-actions { display: flex; justify-content: flex-end; gap: 8px; }
  .chooser-actions select { margin-right: auto; max-width: 55%; }
  .chooser-confirm { position: fixed; inset: 0; display: grid; place-items: center; background: #0006; }
  .replace-dialog { max-width: 80%; padding: 20px; border: 1px solid var(--line-strong); border-radius: 10px; background: var(--surface); }
  .chooser-confirm h2 { margin: 0; }
  .chooser-confirm p { overflow-wrap: anywhere; }
</style>
