// Gateway-only adapter for the official npm Web project dialog. The client owns
// its form, validation, ordering and submit action. Never inspect Vue internals.
(() => {
  if (document.querySelector('meta[name="fnos-entry"]')?.content === 'lan') return
  const bridge = window.kimiFnosProjects
  const instance = document.querySelector('meta[name="fnos-instance"]')
  if (!bridge || !instance || bridge.ready) return

  const style = document.createElement('style')
  style.textContent = `
    .fnos-project-picker{display:grid;gap:8px;min-width:0;margin-block:8px;color:var(--color-text,CanvasText);font-size:13px}
    .fnos-project-picker select,.fnos-project-picker button{min-width:0;max-width:100%;min-height:36px;padding:6px 10px;background:var(--color-surface,Canvas);color:inherit;border:1px solid var(--color-line,GrayText);border-radius:8px;font:inherit;text-align:start;overflow-wrap:anywhere}
    .fnos-project-picker button{cursor:pointer;text-align:center}
    .fnos-project-picker :disabled{opacity:.55;cursor:default}
    .fnos-project-picker [role=alert]{color:var(--color-danger,CanvasText)}
    .fnos-project-picker :is([role=status],[role=alert]):empty{display:none}
    .fnos-dir-status{font-size:12px;color:var(--color-text-muted,GrayText);overflow-wrap:anywhere}
    @media(pointer:coarse){.fnos-project-picker :is(select,button){min-height:44px}}
  `
  document.head.append(style)

  const resumeKey = 'kimicode.fnos-project-resume'

  function attach(panel) {
    const name = panel.querySelector('input')
    const host = panel.querySelector('.we-source-select')
    const header = panel.querySelector('.we-dirs-head')
    const submit = panel.querySelector('.ui-dialog__foot .ui-button--primary')
    if (!name || !host || !header || !submit) return
    const localHost = host.textContent
    const controller = new AbortController()
    const { signal } = controller
    const picked = new Set()
    const renewed = new Set()
    let projects = []
    let busy = false
    let submitting = false
    let picking = false
    let cancelPick = null
    const picker = document.createElement('div')
    picker.className = 'fnos-project-picker'
    const select = document.createElement('select')
    select.setAttribute('aria-label', '选择控制面板已授权的目录')
    const error = document.createElement('div')
    error.setAttribute('role', 'alert')
    const progress = document.createElement('div')
    progress.setAttribute('role', 'status')
    const renew = document.createElement('div')
    const button = document.createElement('button')
    button.type = 'button'
    button.textContent = '从飞牛新增授权'
    const cancelButton = document.createElement('button')
    cancelButton.type = 'button'
    cancelButton.textContent = '取消选择'
    cancelButton.hidden = true
    cancelButton.onclick = () => cancelPick?.()
    picker.append(select, button, cancelButton, renew, progress, error)
    header.after(picker)

    const rows = () => [...panel.querySelectorAll('.we-dir-row[data-dir-key]')]
    const paths = () => rows().map(row => row.dataset.dirKey)
    function update() {
      const local = host.textContent === localHost
      if (picker.hidden === local) picker.hidden = !local
      for (const control of picker.querySelectorAll('button,select')) {
        control.disabled = control === cancelButton ? !picking : busy
      }
      cancelButton.hidden = !picking
      for (const row of rows()) {
        const path = row.dataset.dirKey
        let status = row.querySelector('.fnos-dir-status')
        if (!local) { status?.remove(); continue }
        if (!status) {
          status = document.createElement('div')
          status.className = 'fnos-dir-status'
          ;(row.querySelector('.we-dir-copy') || row).append(status)
        }
        const label = projects.some(p => p.usable && (p.path === path || path.startsWith(p.path + '/')))
          ? '控制面板已授权' : renewed.has(path) ? '重新授权 · 待更新'
          : projects.some(p => p.path === path) ? '授权失效'
          : picked.has(path) ? '新授权 · 待加入控制面板' : '需从飞牛新增授权'
        if (status.textContent !== label) status.textContent = label
      }
    }

    async function refresh() {
      projects = await bridge.panelDirectories()
      if (signal.aborted) return
      select.replaceChildren(new Option('选择已授权目录', ''))
      renew.replaceChildren()
      for (const { path, usable } of projects) {
        if (usable) select.add(new Option(path, path))
        else {
          const retry = document.createElement('button')
          retry.type = 'button'
          retry.textContent = '重新授权 · ' + path
          retry.onclick = () => pick(path)
          renew.append(retry)
        }
      }
      update()
    }

    function append(dirs) {
      if (signal.aborted || !dirs.length || picker.hidden) return
      const add = panel.querySelector('.we-add-directory')
      if (!add || add.disabled) throw new Error('项目表单未就绪，请稍后重试。')
      // Only this synchronous invocation of the upstream folder picker sees a
      // directory provider. Outside this call the client stays in Web mode.
      let used = false
      bridge.directoryPicker = { showOpenDialog({ properties }) {
        if (!properties.includes('openDirectory')) throw new Error('仅支持选择目录。')
        used = true
        return { canceled: false, filePaths: dirs }
      } }
      try { add.click() } finally { delete bridge.directoryPicker }
      if (!used) throw new Error('该版本的目录选择接口已变更，请使用原生目录选择。')
    }

    async function run(operation) {
      if (busy || signal.aborted) return
      busy = true
      error.textContent = ''
      progress.textContent = ''
      update()
      try { await operation() }
      catch (cause) { if (!signal.aborted) error.textContent = cause?.message || '无法读取飞牛授权，请重试。' }
      finally { busy = false; update() }
    }
    function pick(path) {
      return run(async () => {
        const attempt = new AbortController()
        const onPanelAbort = () => attempt.abort()
        signal.addEventListener('abort', onPanelAbort, { once: true })
        cancelPick = () => attempt.abort()
        picking = true
        update()
        try {
          const dirs = await bridge.pickDirectories(path, attempt.signal)
          if (signal.aborted || picker.hidden) return
          if (!Array.isArray(dirs) || !dirs.length) {
            progress.textContent = attempt.signal.aborted
              ? '已取消飞牛目录授权，未添加目录；当前填写内容已保留。'
              : '已取消或选择窗口已关闭，未添加目录；当前填写内容已保留。'
            return
          }
          for (const directory of dirs) (path ? renewed : picked).add(directory)
          await refresh()
          if (signal.aborted || picker.hidden) return
          append(dirs)
          if (!signal.aborted && !picker.hidden) progress.textContent = '已加入当前表单目录，创建项目时将确认写入控制面板。'
        } finally {
          signal.removeEventListener('abort', onPanelAbort)
          picking = false
          cancelPick = null
        }
      })
    }
    button.onclick = () => pick()
    select.onchange = () => {
      const path = select.value
      select.value = ''
      if (path) void run(() => append([path]))
    }
    function beforeSubmit(event) {
      if (submitting || picker.hidden || (submit.disabled && !busy)) return
      event.preventDefault()
      event.stopImmediatePropagation()
      if (busy) {
        progress.textContent = '正在处理飞牛目录授权，请稍候再点击创建。'
        return
      }
      void run(async () => {
        await new Promise(resolve => setTimeout(resolve, 0))
        if (signal.aborted || picker.hidden) return
        const draft = { name: name.value.trim(), dirs: paths() }
        const ok = await bridge.prepareProject(draft, [...picked], [...renewed], text => {
          if (!signal.aborted) progress.textContent = text
        })
        if (!ok) {
          if (!signal.aborted && !picker.hidden) progress.textContent = '已取消目录授权更新，未提交创建；当前填写内容已保留。'
          return
        }
        if (signal.aborted || picker.hidden) return
        if (draft.name !== name.value.trim() || JSON.stringify(draft.dirs) !== JSON.stringify(paths())) {
          progress.textContent = '目录授权已处理，但表单内容在此期间有修改；请确认当前内容后再次点击创建。'
          return
        }
        if (submit.disabled) {
          progress.textContent = '目录授权已核对，请补齐名称或目录后再次点击创建。'
          return
        }
        progress.textContent = ''
        submitting = true
        try { submit.click() } finally { submitting = false }
      })
    }
    submit.addEventListener('click', beforeSubmit, { capture: true, signal })
    name.addEventListener('keydown', event => {
      if (event.key === 'Enter' && !event.isComposing && event.keyCode !== 229) beforeSubmit(event)
    }, { capture: true, signal })
    const observer = new MutationObserver(update)
    observer.observe(panel, { childList: true, subtree: true, characterData: true })
    void run(refresh)
    return () => { observer.disconnect(); controller.abort() }
  }

  // New roots are registered when the service restarts. Finish a confirmed
  // draft against the new instance before the official client lists projects.
  let resumeId
  async function resume() {
    let draft
    try { draft = bridge.takeProject() } catch { return }
    if (!draft) return
    const [root, ...extra] = draft.dirs
    const endpoint = `/app/kimicode/web/instance/${instance.content}/api/v1/workspaces`
    async function request(path = '', method = 'GET', body) {
      const response = await fetch(endpoint + path, { method, headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body), signal: AbortSignal.timeout(15000) })
      const result = await response.json()
      if (!response.ok || result.code !== 0) throw new Error('workspace')
      return result.data
    }
    async function apply() {
      const existing = (await request()).items.find(item => item.root === root && !item.host_id)
      if (existing) {
        const additional_dirs = [...new Set([...(existing.additional_dirs || []), ...extra])]
        if (existing.name !== draft.name || extra.length) {
          await request('/' + encodeURIComponent(existing.id), 'PATCH', { name: draft.name, additional_dirs })
        }
        return existing.id
      }
      const created = await request('', 'POST', { root, name: draft.name, additional_dirs: extra })
      return created.id
    }
    for (let attempt = 0; attempt < 5; attempt++) {
      if (attempt) {
        if (Date.now() - draft.time >= 180000) break
        await new Promise(resolve => setTimeout(resolve, attempt * 400))
      }
      try { resumeId = await apply(); return } catch {}
    }
    try {
      if (Date.now() - draft.time < 180000) sessionStorage.setItem(resumeKey, JSON.stringify(draft))
    } catch {}
    bridge.notify('授权已更新，项目未能自动恢复；草稿已保留，请稍后刷新工作台重试。')
  }
  bridge.ready = resume().catch(() => bridge.notify('授权已更新，项目未能自动恢复。请重新打开项目。'))
  let current, dispose
  new MutationObserver(() => {
    const panel = document.querySelector('.we-panel')
    if (current !== panel) {
      dispose?.()
      current = panel
      dispose = panel && attach(panel)
    }
    if (resumeId && !document.querySelector('.gload')) {
      const open = document.querySelector(`[data-ws-id="${CSS.escape(resumeId)}"] .gh-add`)
      if (open && !open.disabled) {
        resumeId = undefined
        open.click()
      }
    }
  }).observe(document.documentElement, { childList: true, subtree: true })
})()
