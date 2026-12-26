const W = 880, HH = 600, SIDE = 304
const old = (await tools.get_editor_state({})).pages || []
const gone = old.map(p => p.id).filter(id => id === 'pg-light' || id === 'pg-dark')
if (gone.length) await tools.delete_nodes({ ids: gone })

const lights = H('traffic lights', ['#FF5F57', '#FEBC2E', '#28C840'].map((f, i) => ({ type: 'ellipse', name: 'light ' + i, width: 12, height: 12, fill: f })), { gap: '$space/8' })
const bar = (title, right = []) => H('titlebar', [H('left', [lights], { width: 220 }), H('mid', [T(title, 'Body strong')], { width: FILL, justifyContent: 'center' }), H('right', right, { width: 220, justifyContent: 'end', gap: '$space/8' })], { width: FILL, height: 48, padding: [0, '$space/12', 0, '$space/16'], fill: c('bg/window') })
const gear = H('设置', [I('settings', 16, 'text/primary')], { width: 32, height: 32, justifyContent: 'center', cornerRadius: '$radius/m' })
const mainBar = () => bar('Lan Mouse', [Btn('secondary', '添加设备'), gear])
const win = (id, name, kids, x = {}) => F(name, 'vertical', kids, { id, width: W, height: HH, clip: true, cornerRadius: '$radius/l', fill: c('bg/window'), ...border(), ...x })
const dots = () => { const out = []; for (let y = 20; y < 500; y += 24) for (let x = 20; x < W - SIDE; x += 24) out.push(`M${x} ${y}h2v2h-2z`); return { type: 'path', name: 'dots', geometry: out.join(''), viewBox: [0, 0, W - SIDE, 500], x: 0, y: 0, width: W - SIDE, height: 500, fill: c('desk/dot') } }
const hint = kids => H('hint', kids, { width: FILL, height: 48, padding: [0, '$space/16'], gap: '$space/8', fill: c('bg/window') })
const Keys = (small) => H('keys', ['⌃', '⇧', '⌥', '⌘'].map(k => R('key', { Key: k }, { name: k })), { gap: '$space/4' })
const back = () => hint([T('随时拿回键鼠：同时按住左侧的', 'Caption', 'text/secondary'), Keys()])
// 三台机器并排，位置和桌上一致
const desk = (d, foot = back()) => V('desk', [F('canvas', 'none', [dots(), ...d.map(([k, Name, Status, sel], i) => R('dev-' + k, { Name, Status }, { name: Name, x: 16 + i * 184, y: 195, ...(sel ? { stroke: c('text/primary'), strokeWidth: 2 } : {}) }))], { width: FILL, height: FILL, clip: true, fill: c('bg/desk') }), line(), foot], { height: FILL })
const body = (left, side) => H('body', [left, { type: 'rectangle', name: 'divider', width: 1, height: FILL, fill: c('line/default') }, side], { width: FILL, height: FILL, alignItems: 'start' })
const side = kids => V('details', kids, { width: SIDE, height: FILL, padding: '$space/20', gap: '$space/16', fill: c('bg/window') })
const row = (label, right) => H('row ' + label, [T(label, 'Body', 'text/secondary'), H('value', right, { width: FILL, justifyContent: 'end', gap: '$space/8' })], { width: FILL, height: 32 })
const posBtn = (ic, label, on) => V('pos ' + label, [I(ic, 16, on ? 'accent/text' : 'text/secondary'), T(label, 'Caption', on ? 'accent/text' : 'text/secondary')], { width: FILL, alignItems: 'center', gap: '$space/2', padding: ['$space/6', 0], cornerRadius: '$radius/s', ...(on ? { fill: c('accent/soft') } : {}) })
const pos = p => H('position', [['arrow-left', '左边'], ['arrow-right', '右边'], ['arrow-up', '上面'], ['arrow-down', '下面']].map(([i, l]) => posBtn(i, l, l === p)), { width: FILL, padding: '$space/2', gap: '$space/2', cornerRadius: '$radius/m', ...border() })
const head = (name, sub, col) => H('head', [V('names', [T(name, 'Title'), T(sub, 'Caption', col)]), R('toggle-on', null, { name: '启用' })], { width: FILL })
const studioSide = here => side([
  head('studio', here ? '键鼠在这里' : '已连接，延迟 2 毫秒', here ? 'accent/text' : 'ok/text'),
  V('where', [T('在这台 Mac 的', 'Body', 'text/secondary'), pos('右边')], { gap: '$space/8' }), line(),
  V('facts', [row('地址', [T('192.168.1.21', 'Mono')]), row('系统', [T('macOS')]), row('版本', [T('0.12.0，和本机一致')]), row('互相信任', [I('check', 14, 'ok/text'), T('是', 'Body')])], { gap: 0 }),
  H('gap', [], { height: FILL }), H('foot', [Btn('ghost', '高级选项'), Btn('danger', '移除')], { width: FILL, justifyContent: 'space_between' }),
])
const desktop = ['offline', 'desktop', '不在线']
const mac = ['local', 'macbook', '本机']
const macHere = ['here', 'macbook', '本机，键鼠在这里']
const modal = (w, kids) => F('scrim', 'horizontal', [V('dialog', kids, { width: w, padding: '$space/24', gap: '$space/16', cornerRadius: '$radius/l', fill: c('bg/raised'), ...border() })], { layoutPosition: 'absolute', x: 0, y: 0, width: W, height: HH, justifyContent: 'center', alignItems: 'center', fill: c('bg/scrim') })
const nearList = [['studio', 'macOS，192.168.1.21'], ['desktop', 'Windows，192.168.1.22']]
const list = (rows, x = {}) => V('nearby list', rows.flatMap((r, i) => i ? [line(), r] : [r]), { cornerRadius: '$radius/m', clip: true, ...border(), ...x })
const near = () => list(nearList.map(([Name, Detail]) => R('nearby', { Name, Detail }, { name: Name, width: FILL })))
const input = (label, value, w, col = 'text/primary') => V('field ' + label, [T(label, 'Caption', 'text/secondary'), H('input', [T(value, 'Mono', col)], { width: FILL, height: 34, padding: [0, '$space/12'], cornerRadius: '$radius/m', fill: c('bg/window'), ...border('line/strong') })], { width: w, gap: '$space/4' })
const center = (kids, w = 440) => F('center', 'vertical', [V('content', kids, { width: w, gap: '$space/20' })], { width: FILL, height: FILL, justifyContent: 'center', alignItems: 'center', fill: c('bg/desk') })
const perm = (ic, title, why, ok) => H('perm ' + title, [I(ic, 20, 'text/secondary'), V('texts', [T(title, 'Body strong'), P(why, 'Caption')]), ok ? H('allowed', [I('check', 14, 'ok/text'), T('已允许', 'Body', 'ok/text')], { gap: '$space/4' }) : Btn('primary', '打开系统设置')], { width: FILL, padding: '$space/16', gap: '$space/12', fill: c('bg/raised') })
const sec = (title, rows) => V('section ' + title, [T(title, 'Heading'), V('rows', rows.flatMap((r, i) => i ? [line(), r] : [r]), { cornerRadius: '$radius/m', clip: true, fill: c('bg/raised'), ...border() })], { gap: '$space/8' })
const set = (title, sub, right) => H('setting ' + title, [V('texts', [T(title, 'Body strong'), ...(sub ? [T(sub.t || sub, sub.m ? 'Mono' : 'Caption', 'text/secondary')] : [])]), H('control', right, { gap: '$space/8' })], { width: FILL, padding: ['$space/8', '$space/16'], minHeight: 52 })

const normal = (id, name, extra = []) => win(id, name, [mainBar(), line(), body(desk([desktop, macHere, ['online', 'studio', '已连接', true]]), studioSide(false)), ...extra])
const empty = (id, name, extra = []) => win(id, name, [bar('Lan Mouse', [gear]), line(), center([V('intro', [T('选一台要共用键鼠的电脑', 'Title'), P('请先在那台电脑上打开 Lan Mouse，并连到同一个网络。')], { gap: '$space/6' }), V('near', [near()], { fill: c('bg/raised'), cornerRadius: '$radius/m' }), H('manual', [T('没看到？', 'Body', 'text/secondary'), Btn('ghost', '手动填写地址')], { gap: '$space/4' })]), ...extra])
const screens = [
  ['01', '键鼠在本机', '三台机器按桌上的位置排开，拖动就能换位置。右侧是选中设备的详情。', '需新增：延迟、系统类型。示意数据：desktop、延迟', id => normal(id, '01 键鼠在本机')],
  ['02', '键鼠在 studio', '蓝色永远表示“键鼠在这里”。卡住时可以直接点按钮拿回。', '需新增：当前位置消息、拿回命令', id => win(id, '02 键鼠在 studio', [mainBar(), line(), body(desk([desktop, mac, ['here', 'studio', '键鼠在这里']], hint([I('mouse-pointer-2', 16, 'accent/text'), T('键鼠正在控制 studio', 'Body strong', 'accent/text'), H('push', [], { width: FILL, height: 1 }), Keys(), Btn('primary', '拿回键鼠')])), studioSide(true))])],
  ['03', '首次使用：权限', '缺哪项就让用户开哪项，开完自动变成“已允许”。', '现有检查可直接用', id => win(id, '03 权限', [bar('Lan Mouse'), line(), center([V('intro', [T('先允许 Lan Mouse 使用键盘和鼠标', 'Title'), P('需要两项系统权限。按键只会加密发给你信任的设备。')], { gap: '$space/6' }), V('perms', [perm('mouse-pointer-2', '辅助功能', '移动另一台机器的光标、按下按键', true), line(), perm('keyboard', '输入监控', '读取本机的键盘和鼠标', false)], { cornerRadius: '$radius/m', clip: true, ...border() }), P('打开开关后回到这里，会自动继续。', 'Caption')], 520)])],
  ['04', '首次使用：还没有设备', '同一网络里的设备自动出现，不用先找 IP。', '需新增：局域网发现。示意数据：附近的设备', id => empty(id, '04 还没有设备')],
  ['05', '添加设备', '附近的设备优先，手动地址放在下面。', '需新增：局域网发现。示意数据：附近的设备', id => empty(id, '05 添加设备', [modal(480, [T('添加设备', 'Title'), V('group', [T('附近的设备', 'Body strong'), near()], { gap: '$space/8' }), V('group manual', [T('手动填写', 'Body strong'), H('fields', [input('主机名或 IP', '例如 192.168.1.20', FILL, 'text/secondary'), input('端口', '4242', 88)], { width: FILL, gap: '$space/12' })], { gap: '$space/8' }), H('buttons', [Btn('secondary', '取消'), Btn('primary', '连接')], { width: FILL, justifyContent: 'end', gap: '$space/8' })])])],
  ['06', '配对', '两边核对同一组 6 位数字，点一次就完成双向信任，不再比对长指纹。', '需新增：协议改动。示意数据：配对数字', id => empty(id, '06 配对', [modal(440, [V('intro', [T('和 studio 配对', 'Title'), P('studio 的屏幕上也会出现一组数字，和这里的一样吗？')], { gap: '$space/6' }), H('code', [T('427 819', 'Code')], { width: FILL, height: 96, justifyContent: 'center', cornerRadius: '$radius/m', fill: c('bg/muted') }), P('配对后，两台电脑可以互相控制。如果数字不一样，可能有人冒充 studio，请不要继续。'), H('buttons', [Btn('secondary', '不一样'), Btn('primary', '一样，完成配对')], { width: FILL, justifyContent: 'end', gap: '$space/8' })])])],
  ['07', '连不上', '逐步列出查到了哪一步，并直接给出处理按钮。', '需新增：后台传出失败原因', id => win(id, '07 连不上', [mainBar(), line(), body(desk([desktop, macHere, ['error', 'studio', '还没有互相信任']]), side([head('studio', '连不上', 'bad/text'), P('studio 还没有信任这台 Mac，所以拒绝了连接。配对一次就能解决。', 'Body', 'text/primary'), Btn('primary', '开始配对'), line(), V('checks', [T('检查结果', 'Body strong'), R('check-ok', { Title: '找到地址', Detail: '192.168.1.21' }), R('check-ok', { Title: 'studio 正在运行 Lan Mouse', Detail: '端口 4242 有回应' }), R('check-bad', { Title: '互相信任', Detail: 'studio 的名单里没有这台 Mac' }), R('check-wait', { Title: 'studio 的系统权限', Detail: '连上后才能检查' })], { gap: '$space/2' })]))])],
  ['08', '设置', '日常用不到的都收在这里。', '需新增：开机自动启动', id => win(id, '08 设置', [H('titlebar', [H('left', [lights, Btn('ghost', '返回')], { width: 220, gap: '$space/8' }), H('mid', [T('设置', 'Body strong')], { width: FILL, justifyContent: 'center' }), H('right', [], { width: 220, height: 1 })], { width: FILL, height: 48, padding: [0, '$space/12', 0, '$space/16'] }), line(), F('scroll', 'vertical', [V('content', [
    sec('通用', [set('开机自动启动', null, [R('toggle-on', null, { name: '开机自动启动' })]), set('拿回键鼠', '同时按住左侧的这几个键', [Keys(), Btn('secondary', '更改')]), set('端口', '两台电脑要能互相访问', [T('4242', 'Mono'), Btn('secondary', '更改')])]),
    sec('信任的设备', [set('studio', { t: 'a1:b2:c3:d4 … e5:f6:a7:b8', m: 1 }, [T('可以互相控制', 'Caption', 'text/secondary'), Btn('danger', '移除')])]),
    sec('本机', [set('macbook', { t: '11:22:33:44 … 55:66:77:88', m: 1 }, [Btn('secondary', '复制指纹')]), set('版本 0.12.0', null, [Btn('secondary', '打开日志')])]),
  ], { width: 600, gap: '$space/24' })], { width: FILL, height: FILL, alignItems: 'center', padding: ['$space/20', 0], fill: c('bg/desk') })])],
  ['09', '反复冻结后停止', '看门狗连续重启仍不行时，停下来并说明，键鼠保持可用。', '看门狗正在做（ZZ-536）', id => win(id, '09 已停止', [mainBar(), line(), H('notice', [I('triangle-alert', 18, 'warn/text'), V('texts', [T('共享已停止，本机键鼠可以正常使用', 'Body strong', 'warn/text'), P('后台程序连续几次没有反应，所以不再自动重启。', 'Caption', 'warn/text')]), Btn('secondary', '打开日志'), Btn('primary', '重新启动')], { width: FILL, padding: ['$space/12', '$space/16'], gap: '$space/12', fill: c('warn/soft') }), line(), body(desk([desktop, macHere, ['offline', 'studio', '共享已停止', true]]), side([head('studio', '共享已停止', 'text/secondary'), V('where', [T('在这台 Mac 的', 'Body', 'text/secondary'), pos('右边')], { gap: '$space/8' }), line(), V('facts', [row('地址', [T('192.168.1.21', 'Mono')]), row('互相信任', [I('check', 14, 'ok/text'), T('是')])])]))])],
  ['10', '菜单栏菜单', '不打开窗口也能看状态、拿回键鼠。', '用系统原生菜单，外观随系统', id => {
    const it = (label, right = [], col = 'text/primary') => H('item ' + label, [T(label, 'Body', col), H('right', right, { width: FILL, justifyContent: 'end', gap: '$space/4' })], { width: FILL, height: 30, padding: [0, '$space/12'], cornerRadius: '$radius/s' })
    return V('10 菜单栏', [V('state', [T('键鼠在 studio', 'Body strong', 'accent/text')], { padding: ['$space/6', '$space/12'] }), it('拿回键鼠', [T('⌃⇧⌥⌘', 'Caption', 'text/secondary')]), line(), it('studio', [T('已连接', 'Caption', 'ok/text'), I('check', 14)]), it('desktop', [T('不在线', 'Caption', 'text/secondary')], 'text/secondary'), line(), it('打开 Lan Mouse'), it('设置'), it('退出')], { id, width: 280, padding: '$space/6', gap: '$space/2', cornerRadius: '$radius/l', fill: c('bg/raised'), ...border('line/strong') })
  }],
  ['11', '高级选项', '点详情栏底部的“高级选项”后，在原处展开；命令留空就不执行。', '现有数据可直接用', id => win(id, '11 高级选项', [mainBar(), line(), body(desk([desktop, macHere, ['online', 'studio', '已连接', true]]), side([
    H('back', [Btn('ghost', '返回 studio')], {}), T('高级选项', 'Title'), input('主机名或 IP', '192.168.1.21', FILL), input('端口', '4242', 100), line(),
    input('进入 studio 时运行的命令', '留空则不运行', FILL, 'text/secondary'), input('离开 studio 时运行的命令', '留空则不运行', FILL, 'text/secondary'),
    P('命令在这台 Mac 上运行。', 'Caption')]))])],
  ['12', '更改快捷键', '直接按下新的组合键；至少要两个键，避免误触。', '需新增：从界面更改快捷键', id => win(id, '12 更改快捷键', [mainBar(), line(), body(desk([desktop, macHere, ['online', 'studio', '已连接', true]]), studioSide(false)), modal(420, [V('intro', [T('更改拿回键鼠的快捷键', 'Title'), P('同时按住想用的几个键，松开后确定。区分左右两侧的键。')], { gap: '$space/6' }), H('capture', ['左 ⌃', '左 ⌥', '左 ⌘'].map(k => R('key', { Key: k }, { name: k })), { width: FILL, height: 80, justifyContent: 'center', gap: '$space/8', cornerRadius: '$radius/m', ...border('accent/solid') }), H('buttons', [Btn('ghost', '恢复默认'), H('push', [], { width: FILL, height: 1 }), Btn('secondary', '取消'), Btn('primary', '保存')], { width: FILL, gap: '$space/8' })])])],
  ['13', '最小窗口 760 × 560', '详情栏宽度不变，设备卡片随布局区缩小，文字过长时省略。', '无', id => win(id, '13 最小窗口', [mainBar(), line(), body(V('desk', [F('canvas', 'none', [...[desktop, macHere, ['online', 'studio', '已连接', true]].map(([k, Name, Status, sel], i) => R('dev-' + k, { Name, Status: Status === '本机，键鼠在这里' ? '键鼠在这里' : Status }, { name: Name, x: 12 + i * 146, y: 180, width: 138, height: 86, padding: '$space/8', ...(sel ? { stroke: c('text/primary'), strokeWidth: 2 } : {}) }))], { width: FILL, height: FILL, clip: true, fill: c('bg/desk') }), line(), back()], { height: FILL }), studioSide(false))], { width: 760, height: 560 })],
]
for (const [pid, pname, mode] of [['pg-light', '浅色', 'Light'], ['pg-dark', '深色', 'Dark']]) {
  const kids = []
  screens.forEach(([n, title, note, need, make], i) => {
    const x = (i % 2) * (W + 80), y = Math.floor(i / 2) * (HH + 150), id = (mode === 'Dark' ? 'd' : 's') + n
    kids.push({ ...F('board ' + n, 'vertical', [T(`${n}  ${title}`, 'Board'), T(note, 'Body', 'text/secondary'), T(need, 'Caption', 'text/secondary')], { width: W, height: HUG }), x, y: y - 92 }, { ...make(id), x, y, theme: { Mode: mode } })
  })
  await tools.insert_nodes({ parent_id: null, nodes: [{ type: 'frame', id: pid, page: true, name: pname, layout: 'none', children: kids }] })
  for (const [n] of screens) await tools.get_screenshot({ ids: [(mode === 'Dark' ? 'd' : 's') + n], max_size: 1100 })
}
