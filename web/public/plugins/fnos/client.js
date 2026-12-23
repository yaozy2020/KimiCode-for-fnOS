(() => {
  if (window.__kimiFnosPlugin) return
  window.__kimiFnosPlugin = true

  const BASE = '/app/kimicode/'
  // 写操作令牌：入口页注入时同步可取（WebSocket 握手也要用），临期时同源重取。
  let csrfToken = document.querySelector('meta[name="kimi-csrf"]')?.content || ''
  let csrfExpiresAt = csrfToken ? Date.now() + 1500 * 1000 : 0
  let csrfPending = null

  function refreshCsrf() {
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
    .fnos-nas-button{display:inline-flex;flex:none;align-items:center;justify-content:center;gap:var(--space-1,4px);min-inline-size:var(--composer-control-size,32px);min-block-size:var(--composer-control-size,32px);padding:0 var(--space-2,8px);border:0;border-radius:var(--radius-full,999px);background:var(--color-hover,ButtonFace);color:var(--color-text-muted,CanvasText);font-family:var(--font-ui,inherit);font-size:var(--text-sm,13px);font-weight:var(--weight-medium,500);white-space:nowrap;cursor:pointer;touch-action:manipulation}
    .fnos-nas-button:hover:not(:disabled),.fnos-nas-button:active:not(:disabled){background:var(--color-selected,ButtonFace);color:var(--color-text,CanvasText)}
    .fnos-notice-close:hover{background:var(--color-hover,ButtonFace);color:var(--color-text,CanvasText)}
    @media(forced-colors:active){.fnos-nas-button{border:1px solid ButtonText}}
    .fnos-nas-button:focus-visible,.fnos-notice-close:focus-visible{outline:2px solid var(--color-accent,Highlight);outline-offset:-2px}
    .fnos-nas-button:disabled{opacity:.55;cursor:default}
    .fnos-icon{display:block;inline-size:16px;block-size:16px;flex:none;fill:none;stroke:currentColor;stroke-width:1.7;stroke-linecap:round;stroke-linejoin:round}
    .fnos-notice{position:fixed;z-index:99999;inset-inline-end:max(16px,env(safe-area-inset-right,0px));inset-block-end:max(16px,env(safe-area-inset-bottom,0px));display:flex;align-items:flex-start;gap:var(--space-2,8px);inline-size:min(360px,calc(100% - 32px));padding:var(--space-3,12px);border:var(--p-hairline,1px) solid var(--color-line,GrayText);border-radius:var(--radius-lg,12px);background:var(--color-surface-raised,Canvas);color:var(--color-text,CanvasText);box-shadow:var(--shadow-sm,none);font-family:var(--font-ui,inherit);font-size:var(--text-sm,13px);line-height:1.45;overflow-wrap:anywhere}
    .fnos-notice-mark{display:grid;place-items:center;flex:none;inline-size:20px;block-size:20px;border-radius:var(--radius-full,999px);background:var(--color-success-soft,ButtonFace);color:var(--color-success,CanvasText)}
    .fnos-notice[data-tone="error"] .fnos-notice-mark{background:var(--color-danger-soft,ButtonFace);color:var(--color-danger,CanvasText)}
    .fnos-notice-mark svg{inline-size:12px;block-size:12px}
    .fnos-notice-message{flex:1;min-inline-size:0}
    .fnos-notice-message button{display:block;margin-block-start:var(--space-2,8px);min-block-size:44px;padding:0 12px;border:1px solid currentColor;border-radius:var(--radius-md,8px);color:inherit;background:transparent;font:inherit;cursor:pointer}
    .fnos-notice-close{display:grid;place-items:center;flex:none;inline-size:28px;block-size:28px;margin:-4px -4px -4px 0;padding:0;border:0;border-radius:var(--radius-full,999px);background:transparent;color:var(--color-text-muted,CanvasText);cursor:pointer}
    .fnos-announcer{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
    @media(max-width:720px){.fnos-nas-button-label{display:none}.fnos-nas-button{padding:0}.fnos-notice{inset-block-end:auto;inset-block-start:calc(56px + env(safe-area-inset-top,0px));inset-inline-start:max(12px,env(safe-area-inset-left,0px));inset-inline-end:max(12px,env(safe-area-inset-right,0px));inline-size:auto}}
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

  function render() {
    const actions = document.querySelector('.sidebar-actions')
    if (!actions || projectPaths.length === 0) workspace.remove()
    else if (actions.nextElementSibling !== workspace) actions.after(workspace)

    const input = document.querySelector('input.file-input-hidden[type="file"]')
    const toolbar = document.querySelector('.toolbar-left')
    let button = document.querySelector('.fnos-nas-button')
    if (!input || !toolbar || projectPaths.length === 0) {
      button?.remove()
      return
    }
    if (!button) {
      button = document.createElement('button')
      button.type = 'button'
      button.className = 'fnos-nas-button'
      const text = document.createElement('span')
      text.className = 'fnos-nas-button-label'
      button.append(icon('M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1ZM8 13h8'), text)
      button.addEventListener('click', chooseNasFile)
    }
    const label = uploading ? '正在添加 NAS 文件…' : '从 NAS 选择'
    const text = button.querySelector('.fnos-nas-button-label')
    if (text.textContent !== label) text.textContent = label
    button.setAttribute('aria-label', label)
    button.title = label
    button.disabled = uploading
    if (button.parentElement !== toolbar) {
      const attachment = toolbar.querySelector('.composer-attach')
      if (attachment?.parentElement === toolbar) attachment.after(button)
      else toolbar.prepend(button)
    }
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
      version.textContent = 'v' + data.version
      description.textContent = data.description || '飞牛工作区、NAS 文件和会话恢复'
    }
    update(pluginManifest || { name: '飞牛适配增强', version: '0.2.0', description: '项目授权、NAS 附件与会话恢复' })
    manifestPromise ||= fetch(`${BASE}plugins/fnos/manifest.json`, { cache: 'no-store' })
      .then(response => { if (!response.ok) throw new Error('manifest'); return response.json() })
      .then(data => {
        if (data?.id !== 'fnos' || typeof data.name !== 'string' || typeof data.version !== 'string') throw new Error('manifest')
        return data
      })
      .catch(() => ({ id: 'fnos', name: '飞牛适配增强', version: '0.2.0', description: '项目授权、NAS 附件与会话恢复' }))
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
  async function loadState() {
    const revision = ++stateRevision
    try {
      const response = await fetch(`${BASE}api/plugin/fnos/state`, { cache: 'no-store', signal: AbortSignal.timeout(15000) })
      const data = await response.json()
      if (revision !== stateRevision || preparingProject) return
      const authorized = response.ok && data.authorized && Array.isArray(data.paths)
      // 旧页不能展示新实例的目录，也不能将旧请求或审批转发给它。
      if (authorized && instance && data.instance && data.instance !== instance) {
        if (!instanceChanged) {
          instanceChanged = true
          instanceMeta.setAttribute('data-expired', '')
          instanceMeta.dispatchEvent(new Event('fnos-instance-changed'))
        }
        if (!document.querySelector('.fnos-notice-reopen')) {
          notify('Kimi 服务已重启。请先保留未发送的内容，再重新打开以同步最新数据。', 'error', true)
        }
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
    if (document.hidden || preparingProject) return
    void refreshCsrf()
    clearTimeout(resumeTimer)
    resumeTimer = setTimeout(loadState, 120)
  }

  function chooseNasFile() {
    if (projectPaths.length === 0 || uploading) return
    const state = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify({ state, time: Date.now() }))
    const url = new URL('/app-auth/pick-user-file', location.origin)
    url.searchParams.set('appName', 'kimicode')
    url.searchParams.set('redirectUri', location.href)
    url.searchParams.set('state', state)
    url.searchParams.set('sidebarGroup', 'myFiles,otherShare,favorites')
    location.assign(url.href)
  }

  function readAuthorization() {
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

  const instanceMeta = document.querySelector('meta[name="fnos-instance"]')
  const instance = instanceMeta?.content
  const resumeKey = 'kimicode.fnos-project-resume'
  const validDir = path => typeof path === 'string' && path.startsWith('/') && !/[\x00-\x1f\x7f]/.test(path)
    && path.slice(1).split('/').every(part => part && part !== '.' && part !== '..')
  const covers = (root, path) => path === root || path.startsWith(root + '/')

  function pickDirectories(path, signal) {
    const method = path ? 'authorizeSharedFile' : 'pickSharedFile'
    const state = 'workspace-' + Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
    const url = new URL(path ? '/app-auth/authorize-shared-file' : '/app-auth/pick-shared-file', location.origin)
    url.search = new URLSearchParams({ appName: 'kimicode', state, sidebarGroup: 'myFiles,otherShare,favorites',
      redirectUri: new URL(BASE + 'index.html', location.origin).href })
    if (path) url.searchParams.set('path', path)
    return new Promise((resolve, reject) => {
      const popup = window.open(url.href, '_blank', 'popup,width=750,height=630')
      if (!popup) return reject(new Error('请允许本页面打开飞牛目录选择窗口。'))
      const deadline = Date.now() + 600000
      const cancel = () => finish([])
      const timer = setInterval(() => {
        if (popup.closed || Date.now() >= deadline) cancel()
      }, 400)
      function finish(paths, error) {
        clearInterval(timer)
        window.removeEventListener('message', receive)
        signal.removeEventListener('abort', cancel)
        popup.close()
        if (error) reject(new Error(error))
        else resolve(paths)
      }
      function receive(event) {
        const data = event.data
        if (event.source !== popup || event.origin !== location.origin || data?.type !== 'fnos-workspace-picker') return
        if (data.state !== state || data.appName !== 'kimicode' || data.method !== method || Date.now() >= deadline) {
          return finish([], '无法核对飞牛目录授权，请重新选择。')
        }
        if (data.status !== 'success') return finish([], data.error === 'access_denied' ? '飞牛未授予目录权限，请检查管理员权限。' : '')
        let paths
        try {
          paths = path && (!data.path || data.path === path) ? [path] : JSON.parse(data.path)
          if (path && paths === path) paths = [path]
        } catch { return finish([], '无法解析飞牛目录。') }
        if (!Array.isArray(paths) || !paths.every(validDir) || (path && (paths.length !== 1 || paths[0] !== path))) {
          return finish([], '返回的目录无效或与原目录不符。')
        }
        finish([...new Set(paths)])
      }
      signal.addEventListener('abort', cancel, { once: true })
      window.addEventListener('message', receive)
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
      progress('正在重启 Kimi，完成后将自动进入项目…')
      const deadline = Date.now() + 90000
      while (Date.now() < deadline) {
        const status = await panelStatus()
        if (status.service === 'running' && draft.dirs.every(dir => status.projects.some(p => p.authorized && p.writable && covers(p.path, dir)))) {
          location.replace(BASE + 'web/')
          return false
        }
        if (status.service !== 'starting') break
        await new Promise(resolve => setTimeout(resolve, 600))
      }
      throw new Error('未能确认服务已恢复，请前往控制面板检查授权和服务状态。')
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

  if (instance) window.kimiFnosProjects = { panelDirectories, pickDirectories, prepareProject, takeProject, notify }

  async function waitForUploadInput() {
    for (let attempt = 0; attempt < 300; attempt++) {
      const input = document.querySelector('input.file-input-hidden[type="file"]')
      if (input && !document.querySelector('.gload')) return input
      await new Promise(resolve => window.setTimeout(resolve, 100))
    }
    return null
  }

  async function waitForAttachment(name, previous) {
    for (let attempt = 0; attempt < 300; attempt++) {
      const attached = [...document.querySelectorAll('[data-attachment-name]')].some(node =>
        !previous.has(node) && node.getAttribute('data-attachment-name') === name && node.getClientRects().length > 0
      )
      if (attached) return true
      await new Promise(resolve => window.setTimeout(resolve, 100))
    }
    return false
  }

  async function addNasFile(path) {
    if (uploading) return
    uploading = true
    render()
    try {
      const response = await fetch(`${BASE}api/plugin/fnos/file`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path }),
      })
      if (!response.ok) {
        const data = await response.json().catch(() => ({}))
        throw new Error(data.error || '文件不在当前飞牛工作区内，或文件类型不受支持。')
      }
      const input = await waitForUploadInput()
      if (!input) throw new Error('当前会话尚未就绪，请先确认工作区信任状态后重试。')
      const blob = await response.blob()
      const file = new File([blob], path.split('/').pop() || 'nas-file', { type: blob.type || 'application/octet-stream' })
      const transfer = new DataTransfer()
      transfer.items.add(file)
      const previous = new Set(document.querySelectorAll('[data-attachment-name]'))
      input.files = transfer.files
      input.dispatchEvent(new Event('change', { bubbles: true }))
      if (!await waitForAttachment(file.name, previous)) {
        throw new Error(`${file.name} 尚未添加成功，请查看工作台提示后重试。`)
      }
      notify(`已将 ${file.name} 添加到当前消息。`, 'success')
    } catch (error) {
      notify(error instanceof Error ? error.message : '无法添加 NAS 文件。')
    } finally {
      uploading = false
      render()
    }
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
      notify('实时连接已断开，正在重连。若持续失败，请在服务概览检查服务状态和项目授权。')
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
    if (csrfToken && sameHost(url) && target.pathname.startsWith(`${BASE}web/`)) {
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
  window.setInterval(refreshCsrf, 600 * 1000)

  const selected = readAuthorization()
  loadState().then(() => {
    if (selected && !instanceChanged) return addNasFile(selected)
  })
  document.addEventListener('visibilitychange', resumeWorkbench)
  window.addEventListener('online', resumeWorkbench)
  window.addEventListener('pageshow', event => { if (event.persisted) resumeWorkbench() })
  new MutationObserver(records => {
    const pluginOnly = records.every(record =>
      [...record.addedNodes, ...record.removedNodes].every(node =>
        node instanceof Element && node.matches('.fnos-workspace,.fnos-nas-button,.fnos-notice')
      )
    )
    if (!pluginOnly) render()
    renderPluginIdentity()
  }).observe(document.documentElement, { childList: true, subtree: true })
  renderPluginIdentity()
})()
