(() => {
  if (window.__kimiFnosPlugin) return
  window.__kimiFnosPlugin = true

  const BASE = '/app/kimicode/'
  const STORAGE_KEY = 'kimicode.fnos-file-authorization'
  let projectPaths = []
  let uploading = false
  let renderedWorkspacePaths = ''

  const style = document.createElement('style')
  style.textContent = `
    .fnos-workspace{min-inline-size:0;margin:0 var(--space-3,12px) var(--space-2,8px);padding:var(--space-2,8px) var(--space-3,12px);border-block-start:var(--p-hairline,1px) solid var(--color-line,GrayText);font-family:var(--font-ui,inherit)}
    .fnos-workspace-label{display:flex;align-items:center;gap:var(--space-2,8px);color:var(--color-text-muted,GrayText);font-size:var(--text-xs,12px);font-weight:var(--weight-medium,500)}
    .fnos-workspace ul{display:grid;gap:var(--space-1,4px);margin:var(--space-1,4px) 0 0;padding:0;list-style:none}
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
    .fnos-notice-close{display:grid;place-items:center;flex:none;inline-size:28px;block-size:28px;margin:-4px -4px -4px 0;padding:0;border:0;border-radius:var(--radius-full,999px);background:transparent;color:var(--color-text-muted,CanvasText);cursor:pointer}
    .fnos-announcer{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
    @media(max-width:720px){.fnos-nas-button-label{display:none}.fnos-nas-button{padding:0}.fnos-notice{inset-block-end:auto;inset-block-start:calc(56px + env(safe-area-inset-top,0px));inset-inline-start:max(12px,env(safe-area-inset-left,0px));inset-inline-end:max(12px,env(safe-area-inset-right,0px));inline-size:auto}}
    @media(pointer:coarse){.fnos-nas-button{min-inline-size:44px;min-block-size:44px}.fnos-notice-close{inline-size:44px;block-size:44px}}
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

  function notify(message, tone = 'error') {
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

  function render() {
    const actions = document.querySelector('.sidebar-actions')
    let badge = document.querySelector('.fnos-workspace')
    if (!actions?.parentElement || projectPaths.length === 0) {
      badge?.remove()
      renderedWorkspacePaths = ''
    } else {
      if (!badge) {
        badge = document.createElement('div')
        badge.className = 'fnos-workspace'
        renderedWorkspacePaths = ''
      }
      const key = JSON.stringify(projectPaths)
      if (renderedWorkspacePaths !== key) {
        const label = document.createElement('span')
        label.className = 'fnos-workspace-label'
        label.append(icon('M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1Z'), '飞牛授权目录')
        const paths = document.createElement('ul')
        for (const path of projectPaths) {
          const item = document.createElement('li')
          const code = document.createElement('code')
          code.textContent = path
          item.appendChild(code)
          paths.appendChild(item)
        }
        badge.replaceChildren(label, paths)
        renderedWorkspacePaths = key
      }
      if (actions.nextElementSibling !== badge) actions.insertAdjacentElement('afterend', badge)
    }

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

  async function loadState() {
    try {
      const response = await fetch(`${BASE}api/plugin/fnos/state`, { cache: 'no-store' })
      const data = await response.json()
      projectPaths = response.ok && data.authorized && Array.isArray(data.paths)
        ? data.paths.filter(path => typeof path === 'string' && path.startsWith('/'))
        : []
    } catch {
      projectPaths = []
    }
    render()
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

  const selected = readAuthorization()
  loadState().then(() => {
    if (selected) return addNasFile(selected)
  })
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) void loadState()
  })
  new MutationObserver(records => {
    const pluginOnly = records.every(record =>
      [...record.addedNodes, ...record.removedNodes].every(node =>
        node instanceof Element && node.matches('.fnos-workspace,.fnos-nas-button,.fnos-notice')
      )
    )
    if (!pluginOnly) render()
  }).observe(document.documentElement, { childList: true, subtree: true })
})()
