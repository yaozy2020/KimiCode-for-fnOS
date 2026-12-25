(() => {
  if (window.__kimiFnosPlugin) return
  window.__kimiFnosPlugin = true

  const BASE = '/app/kimicode/'
  const isLan = document.querySelector('meta[name="fnos-entry"]')?.content === 'lan'
  const PLUGIN_ASSET_BASE = isLan ? `${BASE}web/_plugins/fnos/` : `${BASE}plugins/fnos/`
  const PICK_API_BASE = isLan ? `${BASE}web/api/plugin/fnos/` : `${BASE}api/plugin/fnos/`
  const CALLBACK_PAGE_URL = new URL(isLan ? `${BASE}web/_plugins/fnos/callback.html` : `${BASE}plugins/fnos/callback.html`, location.origin).href
  const PICKER_SIDEBAR = ['myFiles', 'otherShare', 'external', 'remote', 'favorites', 'team']
  const instanceMeta = document.querySelector('meta[name="fnos-instance"]')
  const instance = instanceMeta?.content
  // 写操作令牌：入口页注入时同步可取（WebSocket 握手也要用），临期时同源重取。内网入口不需要 CSRF 令牌。
  let csrfToken = isLan ? '' : (document.querySelector('meta[name="kimi-csrf"]')?.content || '')
  let csrfExpiresAt = csrfToken ? Date.now() + 1500 * 1000 : 0
  let csrfPending = null

  function refreshCsrf() {
    if (isLan) return Promise.resolve('')
    if (csrfToken && Date.now() + 60 * 1000 < csrfExpiresAt) return Promise.resolve(csrfToken)
    if (!csrfPending) {
      csrfPending = fetch(`${BASE}api/csrf`, { credentials: 'same-origin', cache: 'no-store' })
        .then(response => {
          if (!response.ok) throw new Error('csrf')
          return response.json()
        })
        .then(data => {
          csrfToken = typeof data?.token === 'string' ? data.token : ''
          csrfExpiresAt = Date.now() + (Number(data?.expires_in) || 0) * 1000
          return csrfToken
        })
        .catch(() => csrfToken)
        .finally(() => { csrfPending = null })
    }
    return csrfPending
  }

  const isWrite = method => !['GET', 'HEAD', 'OPTIONS'].includes(String(method || 'GET').toUpperCase())
  const needsCsrf = url => {
    if (isLan) return false
    try {
      const target = new URL(url, location.href)
      if (target.origin !== location.origin) return false
      return target.pathname.startsWith(`${BASE}web/`) || target.pathname.startsWith(`${BASE}api/plugin/fnos/`)
    } catch { return false }
  }
  // WebSocket 用 ws/wss，源与页面不同；按主机（含端口）判断即可。
  const sameHost = url => {
    try { return new URL(url, location.href).host === location.host } catch { return false }
  }
  const STORAGE_KEY = 'kimicode.fnos-file-authorization'
  let projectPaths = []
  let uploading = false

  const style = document.createElement('style')
  style.textContent = `
    .fnos-workspace{flex:none;min-inline-size:0;margin:0 var(--space-3,12px) var(--space-1,4px);padding-block-start:var(--space-1,4px);border-block-start:var(--p-hairline,1px) solid var(--color-line,GrayText);font-family:var(--font-ui,inherit)}
    .fnos-workspace summary{display:flex;align-items:center;gap:var(--space-2,8px);min-block-size:32px;padding-inline:var(--space-1,4px);list-style:none;border-radius:var(--radius-md,8px);color:var(--color-text-muted,GrayText);font-size:var(--text-sm,13px);font-weight:var(--weight-medium,500);cursor:pointer;touch-action:manipulation;user-select:none}
    .fnos-workspace[hidden]{display:none!important}
    .fnos-workspace summary::-webkit-details-marker{display:none}
    .fnos-workspace summary:hover,.fnos-workspace summary:active{background:var(--color-hover,ButtonFace);color:var(--color-text,CanvasText)}
    .fnos-workspace summary:focus-visible,.fnos-workspace ul:focus-visible{outline:2px solid var(--color-accent,Highlight);outline-offset:-2px}
    .fnos-workspace summary span{margin-inline-start:auto;font-size:var(--text-xs,12px);font-variant-numeric:tabular-nums}
    .fnos-workspace[open] summary svg:last-child{transform:rotate(90deg)}
    .fnos-workspace ul{display:grid;grid-template-columns:minmax(0,1fr);gap:var(--space-2,8px);max-block-size:min(25vh,210px);max-block-size:min(25dvh,210px);overflow:auto;overscroll-behavior:contain;box-sizing:border-box;margin:0;padding:var(--space-1,4px);list-style:none;line-height:1.4}
    @media(pointer:coarse){.fnos-workspace summary{min-block-size:44px}}
    .fnos-workspace code{font-family:var(--font-mono,monospace);font-size:var(--text-xs,12px);line-height:1.45;color:var(--color-text,CanvasText);overflow-wrap:anywhere;white-space:normal}
    .am-row.fnos-nas-button:disabled{opacity:.55;cursor:default}
    .fnos-notice-close:hover{background:var(--color-hover,ButtonFace);color:var(--color-text,CanvasText)}
    .fnos-notice-close:focus-visible{outline:2px solid var(--color-accent,Highlight);outline-offset:-2px}
    .fnos-icon{display:block;inline-size:16px;block-size:16px;flex:none;fill:none;stroke:currentColor;stroke-width:1.7;stroke-linecap:round;stroke-linejoin:round}
    .fnos-notice{position:fixed;z-index:99999;inset-inline-end:max(16px,env(safe-area-inset-right,0px));inset-block-end:max(16px,env(safe-area-inset-bottom,0px));display:flex;align-items:flex-start;gap:var(--space-2,8px);inline-size:min(360px,calc(100% - 32px));padding:var(--space-3,12px);border:var(--p-hairline,1px) solid var(--color-line,GrayText);border-radius:var(--radius-lg,12px);background:var(--color-surface-raised,Canvas);color:var(--color-text,CanvasText);box-shadow:var(--shadow-sm,none);font-family:var(--font-ui,inherit);font-size:var(--text-sm,13px);line-height:1.45;overflow-wrap:anywhere}
    .fnos-notice-mark{display:grid;place-items:center;flex:none;inline-size:20px;block-size:20px;border-radius:var(--radius-full,999px);background:var(--color-success-soft,ButtonFace);color:var(--color-success,CanvasText)}
    .fnos-notice[data-tone="error"] .fnos-notice-mark{background:var(--color-danger-soft,ButtonFace);color:var(--color-danger,CanvasText)}
    .fnos-notice-mark svg{inline-size:12px;block-size:12px}
    .fnos-notice-message{flex:1;min-inline-size:0}
    .fnos-notice-message button{display:block;margin-block-start:var(--space-2,8px);min-block-size:44px;padding:0 12px;border:1px solid currentColor;border-radius:var(--radius-md,8px);color:inherit;background:transparent;font:inherit;cursor:pointer}
    .fnos-notice-close{display:grid;place-items:center;flex:none;inline-size:28px;block-size:28px;margin:-4px -4px -4px 0;padding:0;border:0;border-radius:var(--radius-full,999px);background:transparent;color:var(--color-text-muted,CanvasText);cursor:pointer}
    .fnos-announcer{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
    @media(max-width:720px){.fnos-notice{inset-block-end:auto;inset-block-start:calc(56px + env(safe-area-inset-top,0px));inset-inline-start:max(12px,env(safe-area-inset-left,0px));inset-inline-end:max(12px,env(safe-area-inset-right,0px));inline-size:auto}}
    .fnos-plugin-section{display:flex;flex-direction:column;gap:var(--space-3,12px)}
    .fnos-plugin-section-title{margin:0;color:var(--color-text,CanvasText);font-family:var(--font-ui,inherit);font-size:var(--text-base,15px);font-weight:var(--weight-medium,500)}
    .fnos-plugin-card{display:grid;gap:var(--space-3,12px);min-width:0;padding:var(--space-4,16px);border:var(--p-hairline,1px) solid var(--color-line,GrayText);border-radius:var(--radius-xl,16px);background:var(--color-surface,Canvas);color:var(--color-text,CanvasText);font-family:var(--font-ui,inherit)}
    .fnos-plugin-header{display:flex;align-items:flex-start;gap:var(--space-3,12px);min-width:0}
    .fnos-plugin-icon{display:grid;place-items:center;flex:none;width:36px;height:36px;border-radius:var(--radius-md,8px);background:var(--color-accent-soft,ButtonFace);color:var(--color-accent,CanvasText)}
    .fnos-plugin-icon svg{width:20px;height:20px;fill:none;stroke:currentColor;stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round}
    .fnos-plugin-meta{display:grid;gap:var(--space-1,4px);min-width:0}
    .fnos-plugin-name{font-size:var(--text-sm,13px);font-weight:var(--weight-option-label,600)}
    .fnos-plugin-version{margin-inline-start:var(--space-2,8px);color:var(--color-text-faint,GrayText);font-size:var(--text-xs,12px);font-variant-numeric:tabular-nums}
    .fnos-plugin-description{margin:0;color:var(--color-text-muted,GrayText);font-size:var(--text-xs,12px);line-height:1.5}
    .fnos-plugin-setting{display:grid;gap:var(--space-1,4px);color:var(--color-text-muted,GrayText);font-size:var(--text-xs,12px)}
    .fnos-plugin-setting select{width:100%;min-height:40px;padding:6px 10px;border:1px solid var(--color-line,GrayText);border-radius:var(--radius-md,8px);background:var(--color-surface-raised,Canvas);color:var(--color-text,CanvasText);font:inherit}
    .fnos-plugin-empty[hidden]{display:none!important}
    @media(pointer:coarse){.fnos-plugin-setting select{min-height:44px}}
    @media(forced-colors:active){.fnos-plugin-icon{border:1px solid ButtonText}}
  `
  document.head.appendChild(style)

  const announcer = document.createElement('div')
  announcer.className = 'fnos-announcer'
  announcer.setAttribute('role', 'status')
  ;(document.body || document.documentElement).appendChild(announcer)

  function icon(path) {
    const ns = 'http://www.w3.org/2000/svg'
    const svg = document.createElementNS(ns, 'svg')
    svg.setAttribute('class', 'fnos-icon')
    svg.setAttribute('viewBox', '0 0 24 24')
    svg.setAttribute('aria-hidden', 'true')
    const shape = document.createElementNS(ns, 'path')
    shape.setAttribute('d', path)
    svg.appendChild(shape)
    return svg
  }

  function notify(message, tone = 'error', reopen = false) {
    if (instanceChanged && !reopen) return
    document.querySelector('.fnos-notice')?.remove()
    const item = document.createElement('div')
    item.className = 'fnos-notice'
    item.dataset.tone = tone
    const mark = document.createElement('span')
    mark.className = 'fnos-notice-mark'
    mark.appendChild(icon(tone === 'success' ? 'm5 12 4 4L19 6' : 'M12 5v9m0 4h.01'))
    const text = document.createElement('span')
    text.className = 'fnos-notice-message'
    text.textContent = message
    if (reopen) {
      const button = document.createElement('button')
      button.type = 'button'
      button.className = 'fnos-notice-reopen'
      button.textContent = location.pathname.includes('/sessions/') ? '重新打开当前会话' : '重新打开工作台'
      button.addEventListener('click', () => location.reload())
      text.appendChild(button)
    }
    const close = document.createElement('button')
    close.type = 'button'
    close.className = 'fnos-notice-close'
    close.setAttribute('aria-label', '关闭提示')
    close.appendChild(icon('m6 6 12 12M18 6 6 18'))
    close.addEventListener('click', () => item.remove())
    item.append(mark, text, close)
    ;(document.body || document.documentElement).appendChild(item)
    announcer.replaceChildren(message)
    if (tone === 'success') window.setTimeout(() => { if (!item.contains(document.activeElement)) item.remove() }, 5000)
  }

  // Reuse the disclosure when the official sidebar remounts after rotation.
  const DISPLAY_KEY = 'kimicode.fnos-workspace-display'
  const validDisplay = value => ['collapsed', 'expanded', 'hidden'].includes(value)
  let displayMode = 'collapsed'
  try {
    const stored = localStorage.getItem(DISPLAY_KEY)
    if (validDisplay(stored)) displayMode = stored
  } catch {}
  let pluginManifest
  let manifestPromise

  const workspace = document.createElement('details')
  workspace.className = 'fnos-workspace'
  workspace.open = displayMode === 'expanded'
  workspace.hidden = displayMode === 'hidden'
  const summary = document.createElement('summary')
  const count = document.createElement('span')
  summary.append(icon('M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1Z'), '飞牛授权目录', count, icon('m9 6 6 6-6 6'))
  workspace.addEventListener('toggle', () => {
    if (displayMode !== 'hidden') displayMode = workspace.open ? 'expanded' : 'collapsed'
    syncPluginControls()
  })
  const directories = document.createElement('ul')
  directories.tabIndex = 0
  directories.setAttribute('aria-label', '已授权的目录路径')
  workspace.append(summary, directories)

  function setProjectPaths(paths) {
    if (paths.length === projectPaths.length && paths.every((path, i) => path === projectPaths[i])) return
    projectPaths = paths
    if (!paths.length) workspace.open = false
    count.textContent = String(paths.length)
    directories.replaceChildren(...paths.map(path => {
      const item = document.createElement('li')
      const code = document.createElement('code')
      code.textContent = path
      item.appendChild(code)
      return item
    }))
  }

  function composerHost() {
    const visible = [...document.querySelectorAll('.composer')].find(el => el.getClientRects().length > 0)
    const scope = visible || document
    const input = scope.querySelector('input.file-input-hidden[type="file"]')
      || (visible ? null : document.querySelector('input.file-input-hidden[type="file"]'))
    const toolbar = (input?.closest('.composer')?.querySelector('.toolbar-left'))
      || (visible && input ? visible.querySelector('.toolbar-left') : null)
      || document.querySelector('.toolbar-left')
    return { input, toolbar }
  }

  // 入口直接放进原生「+」菜单列表（桌面 .add-menu 与手机底部弹层 .msheet-add），紧跟「文件」行，
  // 复用上游 .am-entry / .am-row / .am-icon / .am-name / .am-desc 排版与 [role="menuitem"] 方向键导航，
  // 不往工具栏或模型行塞独立按钮，避免上游 MobileAppShell / toolbar 网格调整导致错位。
  function nasMenuIcon(template) {
    const ns = 'http://www.w3.org/2000/svg'
    const source = template?.querySelector('.am-icon svg')
    const svg = source ? source.cloneNode(false) : document.createElementNS(ns, 'svg')
    if (!source) {
      svg.setAttribute('viewBox', '0 0 24 24')
      svg.setAttribute('width', '14')
      svg.setAttribute('height', '14')
      svg.setAttribute('class', 'kw-icon')
    }
    svg.setAttribute('aria-hidden', 'true')
    svg.removeAttribute('aria-label')
    svg.setAttribute('fill', 'none')
    svg.setAttribute('stroke', 'currentColor')
    if (!svg.getAttribute('stroke-width')) svg.setAttribute('stroke-width', '2')
    if (!svg.getAttribute('stroke-linecap')) svg.setAttribute('stroke-linecap', 'round')
    if (!svg.getAttribute('stroke-linejoin')) svg.setAttribute('stroke-linejoin', 'round')
    const sourcePath = source?.querySelector('path')
    for (const d of [
      'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1Z',
      'M12 11v5m-2.5-2.5h5',
    ]) {
      const path = document.createElementNS(ns, 'path')
      if (sourcePath) {
        for (const attr of sourcePath.attributes) {
          if (attr.name !== 'd') path.setAttribute(attr.name, attr.value)
        }
      }
      path.setAttribute('d', d)
      svg.appendChild(path)
    }
    return svg
  }

  function closeNasMenu(button) {
    const root = button.closest('.add-menu, .msheet-add')
    if (!root) return
    const scrim = root.closest('.sheet-root')?.querySelector('.sheet-scrim')
    if (scrim) scrim.click()
    else root.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  }

  function renderNasEntry() {
    const { input } = composerHost()
    const allowed = !instanceChanged && projectPaths.length > 0 && !!input
    const keep = new Set()
    if (allowed) {
      const menus = [
        ...[...document.querySelectorAll('.add-menu')].map(root => ({ root, container: root.querySelector('.am-scroll') || root })),
        ...[...document.querySelectorAll('.msheet-add')].map(root => ({ root, container: root })),
      ]
      for (const { container } of menus) {
        const first = [...container.children].find(el => el.classList.contains('am-entry') && !el.classList.contains('fnos-nas-entry'))
        if (!first) continue
        let entry = container.querySelector(':scope > .fnos-nas-entry')
        if (entry && first.nextElementSibling !== entry) first.after(entry)
        if (!entry) {
          entry = first.cloneNode(true)
          entry.classList.add('fnos-nas-entry')
          entry.removeAttribute('id')
          entry.querySelectorAll('.am-shortcut, kbd').forEach(node => node.remove())
          entry.querySelectorAll('[id]').forEach(node => node.removeAttribute('id'))
          const button = entry.querySelector('button.am-row') || entry.querySelector('button') || entry
          button.classList.add('fnos-nas-button')
          if (button.tagName === 'BUTTON') button.setAttribute('type', 'button')
          button.setAttribute('role', 'menuitem')
          button.addEventListener('mousedown', event => event.preventDefault())
          button.addEventListener('click', event => {
            event.preventDefault()
            event.stopImmediatePropagation()
            chooseNasFile()
            closeNasMenu(button)
          })
          const iconBox = entry.querySelector('.am-icon')
          if (iconBox) iconBox.replaceChildren(nasMenuIcon(first))
          let nameEl = entry.querySelector('.am-name')
          if (!nameEl) {
            nameEl = document.createElement('span')
            nameEl.className = 'am-name'
            button.prepend(nameEl)
          }
          nameEl.textContent = '从飞牛选择'
          let desc = entry.querySelector('.am-desc')
          if (!desc) {
            desc = document.createElement('span')
            desc.className = 'am-desc'
            nameEl.after(desc)
          }
          desc.textContent = '附件'
          first.after(entry)
          if (container.classList.contains('am-scroll')) container.dispatchEvent(new Event('scroll'))
        }
        for (const dup of container.querySelectorAll(':scope > .fnos-nas-entry')) {
          if (dup !== entry) dup.remove()
        }
        const button = entry.querySelector('.fnos-nas-button') || entry
        const label = uploading ? '添加中…' : '从飞牛选择'
        const nameEl = button.querySelector('.am-name')
        if (nameEl && nameEl.textContent !== label) nameEl.textContent = label
        if ('disabled' in button) button.disabled = uploading
        button.setAttribute('aria-label', '从飞牛选择')
        button.title = label
        keep.add(entry)
      }
    }
    for (const entry of document.querySelectorAll('.fnos-nas-entry')) {
      if (!keep.has(entry)) entry.remove()
    }
  }

  function render() {
    const actions = document.querySelector('.sidebar-actions')
    if (!actions || projectPaths.length === 0) workspace.remove()
    else if (actions.nextElementSibling !== workspace) actions.after(workspace)
    renderNasEntry()
  }

  const pluginControls = []
  function syncPluginControls() {
    for (let index = pluginControls.length - 1; index >= 0; index--) {
      const control = pluginControls[index]
      if (!control.isConnected) pluginControls.splice(index, 1)
      else control.value = displayMode
    }
    workspace.hidden = displayMode === 'hidden'
    if (displayMode === 'expanded') workspace.open = true
    else if (displayMode === 'collapsed' || displayMode === 'hidden') workspace.open = false
  }

  function makePluginCard() {
    const card = document.createElement('article')
    card.className = 'fnos-plugin-card'
    const header = document.createElement('div')
    header.className = 'fnos-plugin-header'
    const mark = document.createElement('span')
    mark.className = 'fnos-plugin-icon'
    mark.append(icon('M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1ZM15 12v5m-2.5-2.5h5'))
    const meta = document.createElement('div')
    meta.className = 'fnos-plugin-meta'
    const title = document.createElement('div')
    title.className = 'fnos-plugin-name'
    const name = document.createElement('span')
    const version = document.createElement('span')
    version.className = 'fnos-plugin-version'
    title.append(name, version)
    const description = document.createElement('p')
    description.className = 'fnos-plugin-description'
    meta.append(title, description)
    header.append(mark, meta)
    const label = document.createElement('label')
    label.className = 'fnos-plugin-setting'
    label.append(document.createTextNode('工作区目录显示'))
    const select = document.createElement('select')
    select.setAttribute('aria-label', '飞牛适配增强：工作区目录显示')
    for (const [value, text] of [['collapsed', '默认收起'], ['expanded', '默认展开'], ['hidden', '隐藏侧栏目录']]) {
      select.add(new Option(text, value))
    }
    select.addEventListener('change', () => {
      displayMode = validDisplay(select.value) ? select.value : 'collapsed'
      try { localStorage.setItem(DISPLAY_KEY, displayMode) } catch {}
      syncPluginControls()
      render()
    })
    label.append(select)
    card.append(header, label)
    select.value = displayMode
    pluginControls.push(select)
    const update = data => {
      name.textContent = data.name
      version.textContent = data.version ? 'v' + data.version : ''
      description.textContent = isLan
        ? '内网入口：只读展示授权目录与侧栏偏好，可选飞牛文件作附件；新增项目授权请走飞牛入口。'
        : (data.description || '飞牛工作区、飞牛文件选择与会话恢复')
    }
    const fallback = { id: 'fnos', name: '飞牛适配增强', description: '项目授权、飞牛文件选择与附件上传' }
    update(pluginManifest || fallback)
    manifestPromise ||= fetch(`${PLUGIN_ASSET_BASE}manifest.json`, { cache: 'no-store' })
      .then(response => { if (!response.ok) throw new Error('manifest'); return response.json() })
      .then(data => {
        if (data?.id !== 'fnos' || typeof data.name !== 'string' || typeof data.version !== 'string') throw new Error('manifest')
        return data
      })
      .catch(() => { manifestPromise = null; return fallback })
    void manifestPromise.then(data => {
      pluginManifest = data
      if (card.isConnected) update(data)
    })
    return card
  }

  function renderPluginIdentity() {
    const panel = document.querySelector('.plugins-panel')
    const view = panel?.querySelector('.pp-view')
    const tabs = panel?.querySelectorAll('.pp-toolbar [role="tab"]')
    const installed = !!view && tabs?.length >= 2 && tabs[1].getAttribute('aria-selected') === 'true'
    let section = panel?.querySelector('.fnos-plugin-section')
    const empty = view?.querySelector('.ui-empty')
    if (!installed || !view) {
      section?.remove()
      if (empty) {
        empty.classList.remove('fnos-plugin-empty')
        empty.hidden = false
      }
      return
    }
    if (empty) {
      empty.classList.add('fnos-plugin-empty')
      empty.hidden = true
    }
    if (!section) {
      section = document.createElement('section')
      section.className = 'fnos-plugin-section'
      const heading = document.createElement('h3')
      heading.className = 'fnos-plugin-section-title'
      heading.textContent = '飞牛内置插件'
      section.append(heading, makePluginCard())
      view.prepend(section)
    }
  }

  syncPluginControls()

  let stateRevision = 0
  let instanceChanged = false
  let preparingProject = false

  function markInstanceExpired() {
    if (instanceChanged) return
    activePickCancel?.()
    instanceChanged = true
    instanceMeta?.setAttribute('data-expired', '')
    instanceMeta?.dispatchEvent(new Event('fnos-instance-changed'))
    setProjectPaths([])
    render()
    if (!document.querySelector('.fnos-notice-reopen')) {
      notify('Kimi 服务已重启。请先保留未发送的内容，再重新打开以同步最新数据。', 'error', true)
    }
  }

  async function loadState() {
    const revision = ++stateRevision
    if (isLan) {
      // 独立反代只走原生工作区接口（已由策略按有效授权过滤），不碰面板管理接口。
      if (!instance || instanceChanged) {
        setProjectPaths([])
        render()
        return
      }
      try {
        const response = await fetch(`${BASE}web/instance/${instance}/api/v1/workspaces`, { cache: 'no-store', signal: AbortSignal.timeout(15000) })
        if (response.status === 409) {
          if (revision === stateRevision) markInstanceExpired()
          return
        }
        const data = response.ok ? await response.json().catch(() => null) : null
        if (revision !== stateRevision || instanceChanged) return
        const items = data?.code === 0 && Array.isArray(data.data?.items) ? data.data.items : []
        const roots = [...new Set(items.filter(item => item && !item.host_id && typeof item.root === 'string' && item.root.startsWith('/')).map(item => item.root))]
        setProjectPaths(roots)
      } catch {
        if (revision !== stateRevision || instanceChanged) return
        setProjectPaths([])
      }
      render()
      return
    }
    try {
      const response = await fetch(`${BASE}api/plugin/fnos/state`, { cache: 'no-store', signal: AbortSignal.timeout(15000) })
      const data = await response.json()
      if (revision !== stateRevision || preparingProject) return
      const authorized = response.ok && data.authorized && Array.isArray(data.paths)
      // 旧页不能展示新实例的目录，也不能将旧请求或审批转发给它。
      if (authorized && instance && data.instance && data.instance !== instance) {
        markInstanceExpired()
        return
      }
      setProjectPaths(authorized && !instanceChanged
        ? data.paths.filter(path => typeof path === 'string' && path.startsWith('/'))
        : [])
    } catch {
      if (revision !== stateRevision || preparingProject) return
      setProjectPaths([])
    }
    render()
  }

  let resumeTimer
  function resumeWorkbench() {
    if (document.hidden || preparingProject || (isLan && instanceChanged)) return
    if (!isLan) void refreshCsrf()
    clearTimeout(resumeTimer)
    resumeTimer = setTimeout(loadState, 120)
  }

  const PICK_RESULT_KEY = 'kimicode.fnos-pick-result'
  const NATIVE_PICK_TIMEOUT_MS = 5 * 60 * 1000
  const WEB_PICK_TIMEOUT_MS = 10 * 60 * 1000
  let activePickCancel = null
  let webPickerRetryUntil = 0

  function readStoredPick() {
    try {
      const raw = localStorage.getItem(PICK_RESULT_KEY)
      return raw ? JSON.parse(raw) : null
    } catch { return null }
  }

  function isAtLeastApi(value, minimum) {
    if (typeof value !== 'string' || !value) return false
    const parse = text => String(text).replace(/^v/i, '').split('.').map(part => parseInt(part, 10) || 0)
    const a = parse(value)
    const b = parse(minimum)
    for (let i = 0; i < Math.max(a.length, b.length); i++) {
      const x = a[i] || 0
      const y = b[i] || 0
      if (x !== y) return x > y
    }
    return true
  }

  function isConsoleEmbeddedFrame() {
    if (window.parent === window) return false
    try {
      return !window.parent.location.pathname.startsWith(`${BASE}web`)
    } catch { return false }
  }

  function parseBridgePayload(raw) {
    if (raw == null) return null
    const outer = typeof raw === 'string' ? JSON.parse(raw) : raw
    if (!outer || typeof outer !== 'object') return null
    if (typeof outer.result === 'string') {
      const inner = JSON.parse(outer.result)
      return inner && typeof inner === 'object' ? inner : null
    }
    if (outer.result && typeof outer.result === 'object') return outer.result
    return outer
  }

  function callNativeBridge(bridge, method, args = [], timeoutMs = 0) {
    const call = Promise.resolve()
      .then(() => bridge.callHandler(method, ...args))
      .then(parseBridgePayload)
    if (!timeoutMs) return call
    let timer
    return Promise.race([
      call,
      new Promise(resolve => { timer = window.setTimeout(() => resolve(null), timeoutMs) }),
    ]).finally(() => window.clearTimeout(timer))
  }

  function withTimeout(promise, ms) {
    let timer
    return Promise.race([
      promise,
      new Promise(resolve => { timer = window.setTimeout(() => resolve(null), ms) }),
    ]).finally(() => window.clearTimeout(timer))
  }

  function isBridgeCancelText(text) {
    const value = String(text || '').trim().toLowerCase()
    if (!value) return false
    return ['operation failed', '操作失败', 'cancel', 'canceled', 'cancelled', 'abort', 'aborted', '取消', '已取消', '用户取消'].includes(value)
      || value.includes('取消')
  }

  // 原生桥取消时多数版本返回空 data，而不是 reject（{code:1,msg:'Operation failed',data:[]} 或 {code:0,data:[]}）。
  function isBridgePickerCancelled(result) {
    if (!result) return true
    const data = Array.isArray(result.data) ? result.data : []
    if (data.length > 0) return false
    if (result.code === 0) return true
    const msg = String(result.msg || '').trim()
    if (!msg) return result.code === 1
    return isBridgeCancelText(msg)
  }

  function prepareNativeBridge() {
    if (isLan || isConsoleEmbeddedFrame()) return Promise.resolve(null)
    const existing = window.flutter_inappwebview
    const appUa = /FNAppVer\/|FNAppType\/|FNOS\//.test(navigator.userAgent || '')
    const bridgeReady = existing && typeof existing.callHandler === 'function'
      ? Promise.resolve(existing)
      : appUa
        ? new Promise(resolve => {
            const timer = window.setTimeout(() => {
              window.removeEventListener('flutterInAppWebViewPlatformReady', onReady)
              resolve(null)
            }, 1500)
            function onReady() {
              window.clearTimeout(timer)
              const current = window.flutter_inappwebview
              resolve(current && typeof current.callHandler === 'function' ? current : null)
            }
            window.addEventListener('flutterInAppWebViewPlatformReady', onReady, { once: true })
          })
        : Promise.resolve(null)
    return bridgeReady.then(bridge => {
      if (!bridge) return null
      return callNativeBridge(bridge, 'getAppMessage', [], 2000)
        .then(info => (info && isAtLeastApi(info.appApi, 'v1.0') ? bridge : null))
        .catch(() => null)
    }).catch(() => null)
  }

  let nativeBridgeState = null
  let nativeBridgePending = null
  if (!isLan) {
    nativeBridgePending = prepareNativeBridge().then(value => {
      nativeBridgeState = value
      return value
    })
  }

  function closeWindowSafely(win) {
    if (win && !win.closed) {
      try { win.close() } catch {}
    }
  }

  function runNativePick(bridge) {
    return new Promise(resolve => {
      let done = false
      let timer = null
      const finish = value => {
        if (done) return
        done = true
        window.clearTimeout(timer)
        if (activePickCancel === cancel) activePickCancel = null
        resolve(value)
      }
      const cancel = () => finish({ handled: true })
      activePickCancel = cancel
      timer = window.setTimeout(() => finish({ handled: true, timeout: true }), NATIVE_PICK_TIMEOUT_MS)
      const params = {
        title: '选择文件',
        okText: '添加',
        directory: false,
        multiple: true,
        sidebarGroup: [...PICKER_SIDEBAR],
      }
      callNativeBridge(bridge, 'pickUserFile', [JSON.stringify(params)], 0)
        .then(value => {
          if (done) return
          if (isBridgePickerCancelled(value)) return finish({ handled: true })
          const raw = Array.isArray(value?.data) ? value.data : (Array.isArray(value?.data?.paths) ? value.data.paths : [])
          const paths = [...new Set(raw.filter(item => typeof item === 'string' && item.startsWith('/')))]
          if (value?.code === 0 && paths.length) return finish({ handled: true, paths })
          finish({ handled: true, error: value?.msg ? String(value.msg) : '飞牛文件选择未完成，请重新选择。' })
        })
        .catch(error => {
          if (done) return
          const message = String(error?.message || error || '')
          finish(isBridgeCancelText(message) ? { handled: true } : { handled: false })
        })
    })
  }

  // 独立内网入口选择页跑在飞牛网关源，redirectUri 指回工作台自己源的回调页：
  // 跨源跳转落回同源后用 postMessage / localStorage / 后端结果信箱三通道回传。
  async function resolveLanAuthBase() {
    try {
      const override = (localStorage.getItem('kimicode.fnos-auth-base') || '').trim()
      if (override) {
        const parsed = new URL(override)
        if (parsed.protocol === 'http:' || parsed.protocol === 'https:') return parsed.origin
      }
    } catch {}
    try {
      const probe = new URL('/app-auth/pick-user-file?appName=kimicode&directory=false', location.origin)
      const response = await fetch(probe, {
        credentials: 'include', cache: 'no-store', redirect: 'manual', signal: AbortSignal.timeout(2000),
      })
      if (response.type === 'opaqueredirect' || ![400, 404, 502].includes(response.status)) return location.origin
    } catch {}
    return `${location.protocol}//${location.hostname}:5666`
  }

  function chooseNasFile() {
    if (instanceChanged || uploading || activePickCancel) return
    const useFrame = /FNAppType\//.test(navigator.userAgent || '')
    const preferWeb = Date.now() < webPickerRetryUntil
    if (preferWeb) webPickerRetryUntil = 0
    if (useFrame) {
      void startWebOrNative(null, true, preferWeb)
      return
    }
    if (!preferWeb && !isLan && nativeBridgeState) {
      void startWebOrNative(null, false, false)
      return
    }
    const popup = window.open('', '_blank', 'popup,width=750,height=630')
    if (!popup) {
      notify('请允许本页面打开飞牛文件选择窗口后重试。')
      return
    }
    try { popup.document.title = '正在打开飞牛选择…' } catch {}
    void startWebOrNative(popup, false, preferWeb)
  }

  async function startWebOrNative(preopenedPopup, useFrame, skipNative = false) {
    if (instanceChanged || uploading || activePickCancel) {
      closeWindowSafely(preopenedPopup)
      return
    }
    let nativeFailed = false
    // 先尝试已就绪的原生桥；冷启动未完成时最多等 800ms 探测结果。
    if (!skipNative && !isLan && (nativeBridgeState || nativeBridgePending)) {
      const bridge = nativeBridgeState || await withTimeout(nativeBridgePending, 800)
      if (bridge && !instanceChanged) {
        closeWindowSafely(preopenedPopup)
        const outcome = await runNativePick(bridge)
        if (instanceChanged) return
        if (outcome && outcome.handled) {
          if (outcome.paths?.length) {
            handlePickResult({ status: 'success', appName: 'kimicode', method: 'pickUserFile', path: outcome.paths })
          } else if (outcome.timeout) {
            handlePickResult({ status: 'timeout' })
          } else if (outcome.error) {
            notify(outcome.error)
          }
          return
        }
        nativeFailed = true
      }
      if (instanceChanged) {
        closeWindowSafely(preopenedPopup)
        return
      }
    }
    await runWebAuthSurface(preopenedPopup, useFrame, nativeFailed)
  }

  async function runWebAuthSurface(existingPopup, useFrame, allowWebRetry = false) {
    if (instanceChanged || uploading || activePickCancel) {
      closeWindowSafely(existingPopup)
      return
    }
    let popup = existingPopup && !existingPopup.closed ? existingPopup : null
    let overlay = null
    let frame = null
    if (useFrame) {
      overlay = document.createElement('div')
      overlay.className = 'fnos-pick-overlay'
      overlay.setAttribute('role', 'dialog')
      overlay.setAttribute('aria-label', '飞牛文件选择')
      overlay.style.cssText = 'position:fixed;inset:0;z-index:2147483000;display:flex;flex-direction:column;background:var(--color-bg,var(--color-surface,Canvas));padding:env(safe-area-inset-top,0px) env(safe-area-inset-right,0px) env(safe-area-inset-bottom,0px) env(safe-area-inset-left,0px)'
      const bar = document.createElement('div')
      bar.style.cssText = 'flex:none;display:flex;align-items:center;justify-content:space-between;gap:12px;padding:10px 14px;border-bottom:1px solid var(--color-line,GrayText);font:14px/1.4 var(--font-ui,system-ui,sans-serif);color:var(--color-text,CanvasText)'
      const title = document.createElement('span')
      title.textContent = '飞牛文件选择'
      const cancel = document.createElement('button')
      cancel.type = 'button'
      cancel.textContent = '取消'
      cancel.style.cssText = 'min-height:36px;padding:0 14px;border:1px solid var(--color-line,GrayText);border-radius:8px;background:transparent;color:inherit;font:inherit;cursor:pointer'
      frame = document.createElement('iframe')
      frame.className = 'fnos-pick-frame'
      frame.title = '飞牛文件选择'
      frame.style.cssText = 'flex:1 1 auto;width:100%;border:0;background:transparent'
      bar.append(title, cancel)
      overlay.append(bar, frame)
      cancel.addEventListener('click', () => finish({ status: 'cancel' }))
      for (const type of ['pointerdown', 'mousedown', 'click', 'touchstart']) {
        overlay.addEventListener(type, event => event.stopPropagation())
      }
      ;(document.body || document.documentElement).appendChild(overlay)
    } else if (!popup) {
      popup = window.open('', '_blank', 'popup,width=750,height=630')
      if (!popup) {
        if (allowWebRetry) {
          webPickerRetryUntil = Date.now() + 60 * 1000
          notify('浏览器拦截了飞牛选择窗口，请再次点击「从飞牛选择」直接打开，或允许弹窗后重试。')
        } else {
          notify('请允许本页面打开飞牛文件选择窗口后重试。')
        }
        return
      }
    }

    let settled = false
    let state = ''
    let closeGrace = null
    let pollingServer = false
    let serverPollDone = null
    const cleanup = () => {
      window.removeEventListener('message', onMessage)
      window.removeEventListener('storage', onStorage)
      window.removeEventListener('focus', onFocus)
      document.removeEventListener('visibilitychange', onFocus)
      window.clearInterval(popupPollTimer)
      window.clearInterval(resultPollTimer)
      window.clearTimeout(timeoutTimer)
      if (closeGrace) window.clearTimeout(closeGrace)
      overlay?.remove()
      closeWindowSafely(popup)
      try { localStorage.removeItem(PICK_RESULT_KEY) } catch {}
      if (activePickCancel === cancelPending) activePickCancel = null
    }
    function finish(result) {
      if (settled) return
      settled = true
      cleanup()
      handlePickResult(result)
    }
    function acceptPayload(data) {
      if (settled || !data || data.type !== 'kimicode:fnos-pick-result' || !state || data.state !== state) return
      if (data.ts && (Date.now() - data.ts > 180000 || Date.now() - data.ts < -60000)) return
      let result = data.result
      if (!result && typeof data.search === 'string') {
        const params = new URLSearchParams(data.search)
        let paths = []
        try { paths = JSON.parse(params.get('path') || '[]') } catch {}
        result = {
          status: params.get('status'),
          error: params.get('error') || '',
          method: params.get('method') || '',
          appName: params.get('appName') || '',
          path: paths,
        }
      }
      if (result && typeof result === 'object') finish(result)
    }
    function onMessage(event) {
      if (event.origin !== location.origin) return
      acceptPayload(event.data)
    }
    function onStorage(event) {
      if (event.key !== PICK_RESULT_KEY || !event.newValue) return
      try { acceptPayload(JSON.parse(event.newValue)) } catch {}
    }
    function onFocus() {
      if (settled || !state) return
      const stored = readStoredPick()
      if (stored && stored.state === state) acceptPayload(stored)
    }
    async function readServerResult() {
      if (settled || !state) return
      try {
        const response = await fetch(`${PICK_API_BASE}auth-result?state=${encodeURIComponent(state)}`, {
          credentials: 'same-origin', cache: 'no-store',
        })
        if (response.status === 409 && !isLan) { markInstanceExpired(); return }
        if (!response.ok || settled) return
        const data = await response.json().catch(() => null)
        if (!settled && data && data.ok && typeof data.search === 'string') {
          acceptPayload({ type: 'kimicode:fnos-pick-result', state, search: data.search, ts: Date.now() })
        }
      } catch {}
    }
    function pollServerResult() {
      if (settled || !state || pollingServer) return Promise.resolve()
      pollingServer = true
      serverPollDone = readServerResult().finally(() => {
        pollingServer = false
        serverPollDone = null
      })
      return serverPollDone
    }
    function cancelPending() {
      finish({ status: 'cancel' })
    }

    activePickCancel = cancelPending
    window.addEventListener('message', onMessage)
    window.addEventListener('storage', onStorage)
    window.addEventListener('focus', onFocus)
    document.addEventListener('visibilitychange', onFocus)
    onFocus()
    const popupPollTimer = window.setInterval(() => {
      if (settled) return
      if (popup && popup.closed && !closeGrace) {
        closeGrace = window.setTimeout(async () => {
          if (settled) return
          onFocus()
          if (settled) return
          // 宽限直读保留立即执行并加锁防轮询穿插；但在途轮询可能已从一次性信箱取走结果而响应晚到，
          // 直读为空时须等在途请求有界收尾（最多 2s）再判取消，避免空响应先到误丢已消费的有效结果。
          const inflight = serverPollDone
          pollingServer = true
          try {
            await readServerResult()
            if (!settled && inflight) await withTimeout(inflight, 2000)
          } finally {
            pollingServer = false
          }
          if (!settled) finish({ status: 'cancel' })
        }, 900)
      }
    }, 400)
    const resultPollTimer = window.setInterval(() => { void pollServerResult() }, 900)
    const timeoutTimer = window.setTimeout(() => finish({ status: 'timeout' }), WEB_PICK_TIMEOUT_MS)

    try {
      const [authBase, beginResponse] = await Promise.all([
        isLan ? resolveLanAuthBase() : Promise.resolve(location.origin),
        fetch(`${PICK_API_BASE}pick-begin`, {
          method: 'POST',
          credentials: 'same-origin',
          cache: 'no-store',
          headers: { 'Content-Type': 'application/json' },
          body: '{}',
        }),
      ])
      if (settled || instanceChanged) return
      const beginData = await beginResponse.json().catch(() => null)
      if (beginResponse.status === 409 && !isLan) { markInstanceExpired(); return }
      if (!beginResponse.ok || typeof beginData?.state !== 'string') {
        finish({ status: 'error' })
        return
      }
      state = beginData.state
      const url = new URL('/app-auth/pick-user-file', authBase)
      url.searchParams.set('appName', 'kimicode')
      url.searchParams.set('directory', 'false')
      url.searchParams.set('multiple', 'true')
      url.searchParams.set('redirectUri', CALLBACK_PAGE_URL)
      url.searchParams.set('state', state)
      url.searchParams.set('sidebarGroup', PICKER_SIDEBAR.join(','))
      if (useFrame) {
        if (frame) frame.src = url.href
      } else if (popup && !popup.closed) {
        popup.location.replace(url.href)
      } else {
        finish({ status: 'cancel' })
        return
      }
      void pollServerResult()
    } catch {
      if (!settled) finish({ status: 'error' })
    }
  }

  function isAuthCancelledResult(result) {
    if (!result || typeof result !== 'object') return false
    const status = String(result.status || '').trim().toLowerCase()
    const error = String(result.error || '').trim().toLowerCase()
    if (status === 'success') return false
    return ['cancel', 'cancelled', 'canceled', 'abort', 'aborted'].includes(status)
      || ['cancelled', 'canceled', 'user_cancelled', 'user_canceled', 'user_cancel'].includes(error)
  }

  function handlePickResult(result) {
    if (instanceChanged || !result) return
    if (isAuthCancelledResult(result)) return
    if (result.status === 'timeout') {
      notify('飞牛文件选择超时，请重新选择。')
      return
    }
    if (result.status !== 'success') {
      if (result.error === 'access_denied') notify('飞牛未授予文件访问权限，请检查权限后重试。')
      else notify('飞牛文件选择未完成，请重新选择。')
      return
    }
    if (result.appName && result.appName !== 'kimicode') {
      notify('飞牛选择结果不属于当前应用，请重新选择。')
      return
    }
    const raw = Array.isArray(result.path) ? result.path : []
    const paths = [...new Set(raw.filter(path => typeof path === 'string' && path.startsWith('/')))]
    if (!paths.length) {
      notify('没有收到飞牛文件路径。')
      return
    }
    void addNasFiles(paths)
  }

  function readAuthorization() {
    if (isLan) return null
    const params = new URLSearchParams(location.search)
    if (params.get('method') !== 'pickUserFile') return null
    const raw = sessionStorage.getItem(STORAGE_KEY)
    sessionStorage.removeItem(STORAGE_KEY)
    const url = new URL(location.href)
    for (const name of ['method', 'state', 'status', 'appName', 'error', 'path']) url.searchParams.delete(name)
    history.replaceState(history.state, '', url)
    try {
      const pending = raw ? JSON.parse(raw) : null
      if (!pending || Date.now() - pending.time > 600000 || pending.state !== params.get('state') || params.get('appName') !== 'kimicode') {
        throw new Error('无法核对飞牛文件授权，请重新选择。')
      }
      if (params.get('status') !== 'success') throw new Error('飞牛文件选择未完成，请重试。')
      const value = JSON.parse(params.get('path') || '[]')
      const path = Array.isArray(value) ? value[0] : null
      if (typeof path !== 'string' || !path.startsWith('/')) throw new Error('没有收到 NAS 文件路径。')
      return path
    } catch (error) {
      notify(error instanceof Error ? error.message : '无法读取飞牛文件授权结果。')
      return null
    }
  }

  const resumeKey = 'kimicode.fnos-project-resume'
  const validDir = path => typeof path === 'string' && path.startsWith('/') && !/[\x00-\x1f\x7f]/.test(path)
    && path.slice(1).split('/').every(part => part && part !== '.' && part !== '..')
  const covers = (root, path) => path === root || path.startsWith(root + '/')

  const DIR_PICK_CANCEL_STATUSES = new Set(['cancel', 'cancelled', 'canceled', 'abort', 'aborted'])
  const DIR_PICK_CANCEL_CODES = new Set(['cancel', 'canceled', 'cancelled', 'abort', 'aborted', 'user_cancel', 'user_canceled', 'user_cancelled'])

  function pickDirectories(path, signal) {
    if (signal?.aborted) return Promise.resolve([])
    const method = path ? 'authorizeSharedFile' : 'pickSharedFile'
    const state = 'workspace-' + Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
    const url = new URL(path ? '/app-auth/authorize-shared-file' : '/app-auth/pick-shared-file', location.origin)
    url.search = new URLSearchParams({ appName: 'kimicode', state, sidebarGroup: 'myFiles,otherShare,favorites',
      redirectUri: new URL(BASE + 'index.html', location.origin).href })
    if (path) url.searchParams.set('path', path)
    return new Promise((resolve, reject) => {
      const popup = window.open(url.href, '_blank', 'popup,width=750,height=630')
      if (!popup) return reject(new Error('请允许本页面打开飞牛目录选择窗口。'))
      let settled = false
      let closeGraceTimer = null
      const deadline = Date.now() + 600000
      const cleanup = () => {
        clearInterval(timer)
        if (closeGraceTimer !== null) clearTimeout(closeGraceTimer)
        window.removeEventListener('message', receive)
        signal?.removeEventListener('abort', onAbort)
      }
      const finish = (paths, error) => {
        if (settled) return
        settled = true
        cleanup()
        if (!popup.closed) popup.close()
        if (error) reject(error instanceof Error ? error : new Error(error))
        else resolve(paths || [])
      }
      const cancel = () => finish([])
      const onAbort = () => finish([])
      const timer = setInterval(() => {
        if (Date.now() >= deadline) return cancel()
        // 回调可能已随关窗派发但尚未投递，给同源同窗口回调留短暂宽限期。
        if (popup.closed && closeGraceTimer === null) {
          closeGraceTimer = setTimeout(cancel, 300)
        }
      }, 200)
      function receive(event) {
        const data = event.data
        if (settled || event.source !== popup || event.origin !== location.origin || data?.type !== 'fnos-workspace-picker') return
        if (data.state !== state || data.appName !== 'kimicode' || data.method !== method || Date.now() >= deadline) {
          return finish([], new Error('无法核对飞牛目录授权，请重新选择。'))
        }
        const status = String(data.status ?? '').trim().toLowerCase()
        const code = String(data.error ?? '').trim().toLowerCase()
        if (DIR_PICK_CANCEL_STATUSES.has(status) || DIR_PICK_CANCEL_CODES.has(code)) return cancel()
        if (status !== 'success') {
          return finish([], new Error(code === 'access_denied' ? '飞牛未授予目录权限，请检查管理员权限。' : '飞牛目录授权未完成，请重试。'))
        }
        let paths
        try {
          paths = path && (!data.path || data.path === path) ? [path] : (Array.isArray(data.path) ? data.path : JSON.parse(data.path))
          if (path && paths === path) paths = [path]
        } catch { return finish([], new Error('无法解析飞牛目录。')) }
        if (!Array.isArray(paths) || !paths.every(validDir) || (path && (paths.length !== 1 || paths[0] !== path))) {
          return finish([], new Error('返回的目录无效或与原目录不符。'))
        }
        finish([...new Set(paths)])
      }
      signal?.addEventListener('abort', onAbort, { once: true })
      window.addEventListener('message', receive)
      if (signal?.aborted) onAbort()
    })
  }

  async function panelStatus() {
    const response = await fetch(BASE + 'api/status', { cache: 'no-store', signal: AbortSignal.timeout(15000) })
    if (!response.ok) throw new Error('无法读取控制面板授权，请刷新工作台。')
    return response.json()
  }

  async function panelDirectories() {
    const { projects } = await panelStatus()
    return projects.map(({ path, authorized, writable }) => ({ path, usable: authorized && writable }))
  }

  async function prepareProject(draft, picked, renewed, progress) {
    const projects = await panelDirectories()
    const paths = []
    const renew = []
    for (const dir of draft.dirs) {
      if (!validDir(dir)) throw new Error('请重新选择有效目录。')
      if (projects.some(p => p.usable && covers(p.path, dir))) continue
      if (projects.some(p => p.path === dir)) {
        if (!renewed.includes(dir)) throw new Error('原目录授权失效，请重新授权。')
        renew.push(dir)
      } else {
        if (!picked.includes(dir)) throw new Error('该目录不在控制面板授权范围内，请从飞牛新增授权。')
        paths.push(dir)
      }
    }
    const roots = paths.filter(path => !paths.some(parent => parent !== path && covers(parent, path)))
    if (!roots.length && !renew.length) return true
    const summary = [...roots.map(path => '新增授权  ' + path), ...renew.map(path => '重新授权  ' + path)]
    if (!window.confirm([...summary, '', '将更新授权并热更新执行环境（失败时自动回退重启 Kimi），主服务保持在线；旧环境中的在途命令可能中断。项目内容可能发送至模型。确认继续？'].join('\n'))) return false
    progress('正在核对目录权限…')
    const record = JSON.stringify({ ...draft, instance, roots, time: Date.now() })
    sessionStorage.setItem(resumeKey, record)
    preparingProject = true
    try {
      const response = await fetch(BASE + 'api/plugin/fnos/projects', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ instance, paths: roots, renew }), signal: AbortSignal.timeout(90000),
      })
      if (!response.ok) {
        const body = await response.json().catch(() => ({}))
        throw new Error(body.error || '未能保存授权，请检查控制面板。')
      }
      if (response.status === 204) {
        sessionStorage.removeItem(resumeKey)
        return true
      }
      if (response.status === 202) {
        // 202 表示后端已同步完成回退重启并通过健康检查，重新加载实例页并按草稿恢复。
        progress('Kimi 已完成重启，正在恢复项目…')
        location.replace(BASE + 'web/')
        return false
      }
      throw new Error('服务未能完成授权更新，请前往控制面板检查授权和服务状态。')
    } catch (error) {
      sessionStorage.removeItem(resumeKey)
      throw error
    } finally {
      preparingProject = false
    }
  }

  function takeProject() {
    const raw = sessionStorage.getItem(resumeKey)
    if (!raw) return
    sessionStorage.removeItem(resumeKey)
    const draft = JSON.parse(raw)
    if (draft.instance === instance || !(Date.now() - draft.time < 180000) || !Array.isArray(draft.roots)
        || typeof draft.name !== 'string' || !Array.isArray(draft.dirs) || !draft.dirs.length || !draft.dirs.every(validDir)) return
    return draft
  }

  if (instance && !isLan) window.kimiFnosProjects = { panelDirectories, pickDirectories, prepareProject, takeProject, notify }

  async function waitForUploadInput() {
    for (let attempt = 0; attempt < 300; attempt++) {
      const { input } = composerHost()
      if (input && !document.querySelector('.gload')) return input
      await new Promise(resolve => window.setTimeout(resolve, 100))
    }
    return null
  }

  const attachmentSelector = '[data-attachment-name], [data-media-att-id]'
  async function waitForAttachment(previous) {
    for (let attempt = 0; attempt < 300; attempt++) {
      // 文件是内联 data-attachment-name，图片/视频常进媒体栏 data-media-att-id（或展示名为「图片 1」），按新增可见节点判断。
      const attached = [...document.querySelectorAll(attachmentSelector)].some(node =>
        !previous.has(node) && (node.getAttribute('data-attachment-name') || node.getAttribute('data-media-att-id')) && node.getClientRects().length > 0
      )
      if (attached) return true
      await new Promise(resolve => window.setTimeout(resolve, 100))
    }
    return false
  }

  function mimeForName(name) {
    const ext = (name.match(/\.([a-z0-9]+)$/i)?.[1] || '').toLowerCase()
    return {
      jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png', gif: 'image/gif', webp: 'image/webp',
      mp4: 'video/mp4', mov: 'video/quicktime', pdf: 'application/pdf',
    }[ext] || 'application/octet-stream'
  }

  const NAS_BATCH_LIMIT = 20
  const NAS_FILE_MAX_BYTES = 16 * 1024 * 1024

  function nasDisplayName(path) {
    const raw = String(path || '').split('/').pop() || 'nas-file'
    return raw.length > 40 ? `${raw.slice(0, 39)}…` : raw
  }

  function nasAttachError(reason, flags = {}) {
    const error = new Error(reason)
    error.reason = reason
    Object.assign(error, flags)
    return error
  }

  function nasReadErrorReason(status, data) {
    const code = data && typeof data.error === 'string' ? data.error : ''
    if (status === 413 || code === 'NAS 文件超过 16 MiB 大小上限') return '超过 16 MiB 大小上限'
    if (code === '静态资源路径无效' || code === 'NAS 文件路径无效') return '文件位置无效或含隐藏目录'
    if (code === '静态资源不存在') return '文件不存在或不是普通文件'
    if (status === 401 || status === 403) return '无读取权限或授权已失效'
    return status ? `读取失败（HTTP ${status}）` : '文件不可读取'
  }

  function updateNasBatchProgress(completed, total, nextPath, initial = false) {
    const message = `正在添加 NAS 附件 ${completed}/${total}${nextPath ? `：${nasDisplayName(nextPath)}` : ''}`
    const noticeMessage = document.querySelector('.fnos-notice[data-tone="progress"] .fnos-notice-message')
    if (noticeMessage) noticeMessage.textContent = message
    else if (initial) notify(message, 'progress')
    announcer.textContent = message
    for (const label of document.querySelectorAll('.fnos-nas-button .am-name')) label.textContent = `添加中 ${completed}/${total}`
  }

  async function attachOneNasFile(path) {
    const name = path.split('/').pop() || 'nas-file'
    let response
    try {
      response = await fetch(`${PICK_API_BASE}file`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path }),
      })
    } catch {
      throw nasAttachError('网络连接失败，请稍后重试')
    }
    if (!response.ok) {
      const data = await response.json().catch(() => ({}))
      throw nasAttachError(nasReadErrorReason(response.status, data))
    }
    const blob = await response.blob()
    if (blob.size > NAS_FILE_MAX_BYTES) throw nasAttachError('超过 16 MiB 大小上限')
    const input = await waitForUploadInput()
    if (!input) {
      throw nasAttachError('当前会话尚未就绪，请先确认工作区信任状态后重试', { composerMissing: true })
    }
    const type = blob.type && blob.type !== 'application/octet-stream' ? blob.type : mimeForName(name)
    const file = new File([blob], name, { type })
    const transfer = new DataTransfer()
    transfer.items.add(file)
    const previous = new Set(document.querySelectorAll(attachmentSelector))
    input.files = transfer.files
    input.dispatchEvent(new Event('change', { bubbles: true }))
    if (!await waitForAttachment(previous)) {
      throw nasAttachError('原生上传未完成，请查看工作台提示后重试')
    }
    return name
  }

  async function addNasFiles(paths) {
    if (uploading) return
    const unique = []
    const seen = new Set()
    for (const path of Array.isArray(paths) ? paths : []) {
      if (typeof path !== 'string' || !path.startsWith('/') || path.length > 4096 || /[\x00-\x1f\x7f]/.test(path)) continue
      if (seen.has(path)) continue
      seen.add(path)
      unique.push(path)
    }
    if (!unique.length) return

    const batch = unique.slice(0, NAS_BATCH_LIMIT)
    const overflowCount = unique.length - batch.length
    uploading = true
    render()
    const added = []
    const failed = []
    let unattemptedCount = 0
    try {
      updateNasBatchProgress(0, batch.length, batch[0], true)
      for (let index = 0; index < batch.length; index++) {
        const path = batch[index]
        if (index > 0) updateNasBatchProgress(index, batch.length, path)
        try {
          added.push(await attachOneNasFile(path))
        } catch (error) {
          failed.push({
            name: nasDisplayName(path),
            reason: typeof error?.reason === 'string' ? error.reason : '添加失败，请重试',
          })
          if (error?.composerMissing) {
            unattemptedCount = batch.length - index - 1
            break
          }
        }
      }
      const totalMissing = failed.length + unattemptedCount + overflowCount
      if (!totalMissing) {
        notify(added.length === 1
          ? `已将 ${added[0]} 添加到当前消息。`
          : `已将 ${added.length} 个文件添加到当前消息。`, 'success')
      } else if (!added.length && totalMissing === 1) {
        notify(`${failed[0].name}：${failed[0].reason}`)
      } else {
        const parts = []
        if (failed.length) {
          parts.push(`${failed.slice(0, 2).map(item => `${item.name}：${item.reason}`).join('；')}${failed.length > 2 ? ` 等 ${failed.length} 项` : ''}`)
        }
        if (unattemptedCount) parts.push(`${unattemptedCount} 个因会话未就绪未继续`)
        if (overflowCount) parts.push(`${overflowCount} 个超出单次 ${NAS_BATCH_LIMIT} 个上限`)
        const head = added.length ? `已添加 ${added.length} 个文件；` : ''
        notify(`${head}${totalMissing} 个未添加（${parts.join('；')}）`, added.length ? 'info' : 'error')
      }
    } finally {
      uploading = false
      render()
    }
  }

  function addNasFile(path) {
    return addNasFiles([path])
  }

  // 给同源写请求补令牌：原生工作台不会自己带，桌面浏览器又没有可用的来源校验信号。
  const nativeFetch = window.fetch
  const sendWithToken = (input, init, token) => {
    const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined))
    if (token) headers.set('X-Kimicode-CSRF', token)
    if (input instanceof Request) return nativeFetch.call(window, new Request(input, { ...init, headers }))
    return nativeFetch.call(window, input, { ...init, headers })
  }
  const dropCsrf = () => { csrfToken = ''; csrfExpiresAt = 0 }
  window.fetch = function (input, init) {
    const url = typeof input === 'string' || input instanceof URL ? String(input) : input?.url ?? ''
    const method = init?.method ?? (input && typeof input === 'object' && 'method' in input ? input.method : 'GET')
    if (isLan) {
      let bound = false
      try {
        const target = new URL(url, location.href)
        bound = !instanceChanged && !!instance && target.origin === location.origin && target.pathname.startsWith(`${BASE}web/instance/${instance}/`)
      } catch {}
      if (bound) {
        return nativeFetch.call(window, input, init).then(response => {
          if (response.status === 409) markInstanceExpired()
          return response
        })
      }
      return nativeFetch.call(window, input, init)
    }
    if (!needsCsrf(url)) return nativeFetch.call(window, input, init)
    const checkInstance = response => {
      if (response.status === 409 && instance && new URL(url, location.href).pathname.startsWith(`${BASE}web/instance/${instance}/`)) {
        resumeWorkbench()
      }
      return response
    }
    if (!isWrite(method)) {
      const target = new URL(url, location.href)
      const archivedList = method.toUpperCase() === 'GET' && instance &&
        target.pathname === `${BASE}web/instance/${instance}/api/v1/sessions` &&
        target.searchParams.get('archived') === 'true'
      if (!archivedList) return nativeFetch.call(window, input, init).then(checkInstance)
      // Pin the URL, method and abort signal before the first attempt. Retry
      // only this idempotent background read, never across instances.
      const original = new Request(input, init)
      const read = () => nativeFetch.call(window, original).then(checkInstance)
      return read().then(async response => {
        if (response.status !== 503 || instanceChanged || preparingProject) return response
        await new Promise(resolve => setTimeout(resolve, 650))
        original.signal.throwIfAborted()
        if (instanceChanged || preparingProject) return response
        void response.body?.cancel().catch(() => {})
        return read()
      })
    }
    return refreshCsrf().then(token => sendWithToken(input, init, token).then(response => {
      if (response.status !== 403) return response
      // 令牌失效：重取后再试一次；Request 的请求体不可重放，只作废令牌。
      dropCsrf()
      if (input instanceof Request) return response
      return refreshCsrf().then(fresh => sendWithToken(input, init, fresh))
    })).then(checkInstance)
  }

  const nativeOpen = XMLHttpRequest.prototype.open
  const nativeSend = XMLHttpRequest.prototype.send
  XMLHttpRequest.prototype.open = function (method, url, ...rest) {
    this.fnosWrite = isWrite(method) && needsCsrf(url)
    return nativeOpen.call(this, method, url, ...rest)
  }
  XMLHttpRequest.prototype.send = function (body) {
    if (!this.fnosWrite) return nativeSend.call(this, body)
    const request = this
    request.addEventListener('load', () => { if (request.status === 403) dropCsrf() }, { once: true })
    refreshCsrf().then(token => {
      if (token) {
        try { request.setRequestHeader('X-Kimicode-CSRF', token) } catch { /* 已发送 */ }
      }
      nativeSend.call(request, body)
    })
  }

  // The official client backs off and reconnects on close. Keep one visible
  // notice for the outage, without stacking a toast for each failed handshake.
  let connectionNotice
  let connectionTimer
  function connectionFailed(event) {
    event.stopImmediatePropagation()
    if (instanceChanged || preparingProject || connectionTimer || connectionNotice) return
    connectionTimer = setTimeout(() => {
      connectionTimer = undefined
      if (instanceChanged || preparingProject) return
      notify(isLan
        ? '实时连接已断开，正在重连。若持续失败，请检查网络连接，或联系管理员在飞牛控制台检查 Kimi 服务状态。'
        : '实时连接已断开，正在重连。若持续失败，请在服务概览检查服务状态和项目授权。')
      connectionNotice = document.querySelector('.fnos-notice')
      if (connectionNotice) connectionNotice.dataset.connection = 'offline'
    }, 1500)
  }
  function connectionOpened() {
    clearTimeout(connectionTimer)
    connectionTimer = undefined
    connectionNotice?.remove()
    connectionNotice = undefined
  }
  const nativeWebSocket = window.WebSocket
  const CSRF_PROTOCOL_PREFIX = 'kimi-csrf.'
  function KimiWebSocket(url, protocols) {
    const target = new URL(url, location.href)
    const offered = protocols === undefined ? [] : (Array.isArray(protocols) ? [...protocols] : [protocols])
    // 令牌走子协议：握手头不进访问日志；只向工作台路径提供，且服务端必须回显其一。
    if (!isLan && csrfToken && sameHost(url) && target.pathname.startsWith(`${BASE}web/`)) {
      offered.push(`${CSRF_PROTOCOL_PREFIX}${csrfToken}`)
    }
    const socket = offered.length
      ? new nativeWebSocket(target.toString(), offered)
      : new nativeWebSocket(target.toString())
    let opened = false
    socket.addEventListener('open', () => { opened = true })
    // 握手失败多半是令牌失效：作废它，让应用的重连重新领取。
    socket.addEventListener('error', () => { if (!opened) dropCsrf() })
    if (instance && sameHost(url) && target.pathname === `${BASE}web/instance/${instance}/api/v1/ws`) {
      socket.addEventListener('open', connectionOpened, { once: true })
      socket.addEventListener('error', connectionFailed)
      const packaged = !!document.querySelector('meta[name="fnos-web"][content="npm"]')
      if (packaged) {
        const expire = () => socket.close()
        instanceMeta.addEventListener('fnos-instance-changed', expire, { once: true })
        socket.addEventListener('close', () => instanceMeta.removeEventListener('fnos-instance-changed', expire), { once: true })
      }
      socket.addEventListener('close', event => {
        if (packaged && instanceChanged) event.stopImmediatePropagation()
        if (!instanceChanged) resumeWorkbench()
      }, { once: true })
    }
    return socket
  }
  KimiWebSocket.prototype = nativeWebSocket.prototype
  Object.setPrototypeOf(KimiWebSocket, nativeWebSocket)
  window.WebSocket = KimiWebSocket
  if (!isLan) window.setInterval(refreshCsrf, 600 * 1000)

  const selected = readAuthorization()
  loadState().then(() => {
    if (!isLan && selected && !instanceChanged) return addNasFile(selected)
  })
  document.addEventListener('visibilitychange', resumeWorkbench)
  window.addEventListener('online', resumeWorkbench)
  window.addEventListener('pageshow', event => { if (event.persisted) resumeWorkbench() })
  new MutationObserver(records => {
    const pluginOnly = records.every(record =>
      [...record.addedNodes, ...record.removedNodes].every(node =>
        node instanceof Element && node.matches('.fnos-workspace,.fnos-nas-entry,.fnos-nas-button,.fnos-notice,.fnos-pick-overlay')
      )
    )
    if (!pluginOnly) render()
    renderPluginIdentity()
  }).observe(document.documentElement, { childList: true, subtree: true })
  renderPluginIdentity()
})()
