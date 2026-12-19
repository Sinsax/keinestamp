<script lang="ts">
  import { onMount } from 'svelte'
  import * as api from '../api'
  import { t } from './i18n/index.svelte'
  import TagGroupsEditor from './TagGroupsEditor.svelte'
  import { validateTagGroups } from './tags'

  let {
    path,
    onClose,
    onSaved = (_groups: api.TagGroup[]) => {},
  }: {
    path: string
    onClose: () => void
    onSaved?: (groups: api.TagGroup[]) => void
  } = $props()

  let groups = $state<api.TagGroup[]>([])
  let dirty = $state(false)
  let loading = $state(true)
  let error = $state('')
  let saving = $state(false)
  let notice = $state('')

  function cloneGroups(list: api.TagGroup[]): api.TagGroup[] {
    return list.map((g) => ({ ...g, tags: [...g.tags] }))
  }

  function detailOf(e: unknown): string {
    return typeof e === 'string' ? e : ((e as { message?: string })?.message ?? String(e))
  }

  async function load() {
    loading = true
    error = ''
    try {
      groups = cloneGroups(await api.getTagGroups(path))
      dirty = false
    } catch (e) {
      error = t('gui.projecttags.loadFailed', { error: detailOf(e) })
    } finally {
      loading = false
    }
  }

  onMount(() => { void load() })

  async function save() {
    if (saving) return
    saving = true
    error = ''
    notice = ''
    try {
      const saved = await api.saveTagGroups(path, validateTagGroups(groups))
      groups = cloneGroups(saved)
      dirty = false
      onSaved(saved)
      onClose()
    } catch (e) {
      error = t('gui.projecttags.saveFailed', { error: detailOf(e) })
    } finally {
      saving = false
    }
  }

  async function followGlobal() {
    if (saving) return
    saving = true
    error = ''
    notice = ''
    try {
      // 删除项目级覆盖，之后跟随全局设置（包括以后对全局的修改）
      const saved = await api.resetProjectTagGroups(path)
      groups = cloneGroups(saved)
      dirty = false
      onSaved(saved)
      notice = t('gui.projecttags.followed')
    } catch (e) {
      error = t('gui.projecttags.saveFailed', { error: detailOf(e) })
    } finally {
      saving = false
    }
  }
</script>

<svelte:window onkeydown={(e) => { if (e.key === 'Escape' && !saving) onClose() }} />

<div class="dialog-overlay" onclick={() => { if (!saving) onClose() }} role="presentation">
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div class="dialog project-tags-dialog" onclick={(e: MouseEvent) => e.stopPropagation()} role="dialog" tabindex="-1">
    <h3>{t('gui.projecttags.title')}</h3>
    <span class="hint">{t('gui.projecttags.hint')}</span>
    {#if loading}
      <div class="tag-empty">{t('common.loading')}</div>
    {:else}
      {#if error}<div class="pt-error">{error}</div>{/if}
      {#if notice}<div class="pt-notice">{notice}</div>{/if}
      <TagGroupsEditor
        bind:groups
        bind:dirty
        onReset={() => void followGlobal()}
        resetLabel={t('gui.projecttags.followGlobal')}
        resetTitle={t('gui.projecttags.followGlobalTitle')}
      />
    {/if}
    <div class="actions">
      <button onclick={onClose} disabled={saving}>{t('common.cancel')}</button>
      <button class="accent" onclick={() => void save()} disabled={saving || loading || !dirty}>
        {saving ? t('common.saving') : t('common.save')}
      </button>
    </div>
  </div>
</div>

<style>
  .project-tags-dialog {
    width: min(560px, 92vw);
    max-height: 82vh;
    overflow-y: auto;
  }
  .hint {
    display: block;
    font-size: 11px;
    color: var(--text-dim);
    margin-bottom: 8px;
  }
  .tag-empty {
    font-size: 11.5px;
    color: var(--text-dim);
    padding: 8px 0;
  }
  .pt-error { font-size: 11.5px; color: var(--error); margin: 6px 0; }
  .pt-notice { font-size: 11.5px; color: var(--success); margin: 6px 0; }
</style>
