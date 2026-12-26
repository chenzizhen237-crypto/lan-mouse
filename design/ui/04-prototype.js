const byName = async (screen, name) => {
  const r = await tools.search_nodes({ within: screen, query: name, limit: 50 })
  const list = r.matches || r.nodes || r.results || r
  const hit = list.find(n => n.name === name && n.type === 'ref') || list.find(n => n.name === name && n.type === 'frame') || list.find(n => n.name === name)
  if (!hit) throw new Error(`${screen}: ${name} not found`)
  return hit.id
}
const go = [
  ['s01', '添加设备', 's05'], ['s01', '设置', 's08'], ['s02', '拿回键鼠', 's01'], ['s02', '设置', 's08'], ['s02', '添加设备', 's05'],
  ['s03', '打开系统设置', 's04'], ['s04', '手动填写地址', 's05'], ['s04', 'studio', 's06'], ['s04', '设置', 's08'],
  ['s05', '取消', 's01'], ['s05', '连接', 's06'], ['s06', '不一样', 's05'], ['s06', '一样，完成配对', 's01'],
  ['s07', '开始配对', 's06'], ['s07', '添加设备', 's05'], ['s07', '设置', 's08'], ['s08', '返回', 's01'], ['s09', '重新启动', 's01'], ['s09', '设置', 's08'],
  ['s01', '高级选项', 's11'], ['s11', '返回 studio', 's01'], ['s08', '更改', 's12'], ['s12', '取消', 's08'], ['s12', '保存', 's08'],
  ['s10', 'item 拿回键鼠', 's01'], ['s10', 'item 打开 Lan Mouse', 's02'], ['s10', 'item 设置', 's08'],
]
const edits = []
for (const [s, n, to] of [...go, ['s01', 'studio', 's02']]) edits.push({ node: await byName(s, n), replace: [{ on: 'click', navigate: to, transition: 'dissolve 150ms' }] })
await tools.set_interactions({ edits })
const have = ((await tools.read_prototype({})).flows || []).map(f => f.name)
if (have.length) await tools.set_prototype({ flows: { remove: have } })
await tools.set_prototype({ device: { width: 880, height: 600 }, flows: { add: [
  { name: '第一次使用：授权并配对', start: 's03' }, { name: '日常使用', start: 's01' }, { name: '修好连不上的设备', start: 's07' }, { name: '反复冻结后恢复', start: 's09' }, { name: '从菜单栏拿回键鼠', start: 's10' }, { name: '最小窗口', start: 's13' },
] } })
const p = await tools.read_prototype({})
text(JSON.stringify({ broken: p.broken, unreachable: p.unreachable, keys: Object.keys(p) }))
const play = async (start, names) => { const r = await tools.simulate_prototype({ start, steps: names.map(n => ({ click: n })) }); text(start + ' ' + JSON.stringify(r).slice(0, 1500)) }
await play('s03', ['打开系统设置', 'studio', '一样，完成配对', 'studio', '拿回键鼠', '设置', '返回', '添加设备', '取消'])
await play('s07', ['开始配对', '不一样', '连接'])
await play('s01', ['高级选项', '返回 studio', '设置', '更改', '保存'])
await play('s09', ['重新启动'])
await play('s10', ['item 拿回键鼠'])
