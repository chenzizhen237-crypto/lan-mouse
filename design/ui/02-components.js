const page = { type: 'frame', id: 'pg-components', page: true, name: '组件', layout: 'none', children: [] }
const old = (await tools.get_editor_state({})).pages || []
for (const p of old) if (p.id === 'pg-components') await tools.delete_nodes({ ids: ['pg-components'] })
await tools.insert_nodes({ parent_id: null, nodes: [page] })
const btn = (kind, fill, fg, x = {}) => H('Button ' + kind, [T('按钮', 'Body strong', fg, { name: 'label', propRefs: { content: 'Label' } })], {
  id: 'btn-' + kind, reusable: true, height: 32, padding: [0, '$space/12'], justifyContent: 'center', cornerRadius: '$radius/m', ...(fill ? { fill: c(fill) } : {}), componentProps: { Label: { type: 'text', default: '确定' } }, ...x })
const toggle = on => H(on ? 'On' : 'Off', [{ type: 'ellipse', name: 'knob', width: 18, height: 18, fill: on ? c('text/on-accent') : c('bg/raised') }], {
  id: on ? 'toggle-on' : 'toggle-off', reusable: true, variantProps: { State: on ? 'On' : 'Off' }, width: 38, height: 22, padding: '$space/2', cornerRadius: '$radius/full', justifyContent: on ? 'end' : 'start', fill: c(on ? 'accent/solid' : 'line/strong') })
// 设备：本机 / 已连接 / 键鼠在这里 / 出错 / 离线
const devs = {
  local: ['bg/raised', 'line/strong', 'laptop', 'text/primary', 'text/secondary', 1], here: ['accent/soft', 'accent/solid', 'mouse-pointer-2', 'accent/text', 'accent/text', 2],
  online: ['bg/raised', 'line/strong', 'monitor', 'text/primary', 'ok/text', 1], error: ['bad/soft', 'bad/text', 'monitor-x', 'text/primary', 'bad/text', 2],
  offline: ['bg/desk', 'line/strong', 'monitor-off', 'text/secondary', 'text/secondary', 1],
}
const dev = ([k, [bg, ln, ic, fg, st, w]]) => F('Device ' + k, 'vertical', [
  I(ic, 20, fg),
  V('names', [T('studio', 'Heading', k === 'offline' ? 'text/secondary' : 'text/primary', { name: 'name', propRefs: { content: 'Name' } }), T('已连接', 'Caption', st, { name: 'status', propRefs: { content: 'Status' } })], {}),
], { id: 'dev-' + k, reusable: true, width: 176, height: 110, padding: '$space/12', justifyContent: 'space_between', cornerRadius: '$radius/m', fill: c(bg), stroke: c(ln), strokeWidth: w, strokeAlignment: 'inner', ...(k === 'offline' ? { strokeDash: [5, 4] } : {}),
  componentProps: { Name: { type: 'text', default: 'studio' }, Status: { type: 'text', default: '已连接' } } })
const near = H('Nearby', [I('monitor', 18, 'text/secondary'), V('names', [T('studio', 'Body strong', 'text/primary', { name: 'name', propRefs: { content: 'Name' } }), T('macOS', 'Caption', 'text/secondary', { name: 'detail', propRefs: { content: 'Detail' } })]), R('btn-secondary', { Label: '配对' }, { name: '配对' })],
  { id: 'nearby', reusable: true, width: 420, padding: ['$space/8', '$space/12'], gap: '$space/12', componentProps: { Name: { type: 'text', default: 'studio' }, Detail: { type: 'text', default: 'macOS' } } })
const chk = (k, ic, col) => F('Check ' + k, 'horizontal', [I(ic, 16, col), V('texts', [P('找到地址', 'Body strong', 'text/primary', { name: 'title', propRefs: { content: 'Title' } }), P('192.168.1.21', 'Caption', 'text/secondary', { name: 'detail', propRefs: { content: 'Detail' } })])],
  { id: 'check-' + k, reusable: true, width: 264, height: HUG, gap: '$space/8', padding: ['$space/6', 0], componentProps: { Title: { type: 'text', default: '找到地址' }, Detail: { type: 'text', default: '192.168.1.21' } } })
const key = H('Key', [T('⌃', 'Body strong', 'text/primary', { name: 'key', propRefs: { content: 'Key' } })], { id: 'key', reusable: true, height: 26, minWidth: 26, padding: [0, '$space/8'], justifyContent: 'center', cornerRadius: '$radius/s', fill: c('bg/muted'), ...border('line/strong'), componentProps: { Key: { type: 'text', default: '⌃' } } })
const place = (n, x, y) => ({ ...n, x, y })
await tools.insert_nodes({ parent_id: 'pg-components', nodes: [
  place(btn('primary', 'accent/solid', 'text/on-accent'), 0, 0), place(btn('secondary', 'bg/raised', 'text/primary', border('line/strong')), 90, 0), place(btn('ghost', null, 'accent/text', { padding: [0, '$space/4'] }), 180, 0), place(btn('danger', null, 'bad/text', { padding: [0, '$space/4'] }), 270, 0),
  { type: 'frame', id: 'toggle', name: 'Toggle', componentSet: true, layout: 'horizontal', gap: '$space/16', x: 0, y: 60, width: HUG, height: HUG, componentProps: { State: { type: 'variant', options: ['On', 'Off'], default: 'On' } }, children: [toggle(true), toggle(false)] },
  ...Object.entries(devs).map((d, i) => place(dev(d), i * 200, 110)),
] })
await tools.insert_nodes({ parent_id: 'pg-components', nodes: [place(near, 0, 260), place(chk('ok', 'check', 'ok/text'), 0, 340), place(chk('bad', 'x', 'bad/text'), 300, 340), place(chk('wait', 'minus', 'text/secondary'), 600, 340), place(key, 0, 420)] })
await tools.get_screenshot({ ids: ['pg-components'], max_size: 1200 })
