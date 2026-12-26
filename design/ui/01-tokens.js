const C = (l, d) => ({ type: 'color', collection: 'Mode', value: [{ value: l }, { value: d, theme: { Mode: 'Dark' } }] })
const N = v => ({ type: 'number', value: v })
const colors = {
  'bg/window': ['#FFFFFF', '#1D1E21'], 'bg/desk': ['#F3F4F6', '#141517'], 'bg/raised': ['#FFFFFF', '#2A2B30'],
  'bg/muted': ['#ECEEF1', '#303238'], 'bg/scrim': ['#11131866', '#00000099'], 'desk/dot': ['#D3D7DD', '#2C2E33'],
  'line/default': ['#DDE0E5', '#3A3C43'], 'line/strong': ['#B9BEC7', '#565A64'],
  'text/primary': ['#17181B', '#F1F2F4'], 'text/secondary': ['#555B66', '#ADB2BC'], 'text/on-accent': ['#FFFFFF', '#0D1428'],
  'accent/solid': ['#2457D6', '#86A6FF'], 'accent/soft': ['#E4ECFF', '#25345C'], 'accent/text': ['#1F4CBD', '#A9C0FF'],
  'ok/text': ['#17683B', '#6AD59A'], 'ok/soft': ['#DFF3E7', '#1C3A2A'],
  'warn/text': ['#7F4F00', '#F0BF6A'], 'warn/soft': ['#FFF0D2', '#40310F'],
  'bad/text': ['#AE2727', '#FF9C96'], 'bad/soft': ['#FDE6E4', '#4A2322'],
}
const vars = {}
for (const [k, [l, d]] of Object.entries(colors)) vars['color/' + k] = { ...C(l, d), codeSyntax: { web: '--' + k.replace('/', '-') } }
for (const n of [2, 4, 6, 8, 12, 16, 20, 24, 32]) vars['space/' + n] = { ...N(n), scopes: ['gap', 'padding'] }
Object.assign(vars, { 'radius/s': { ...N(6), scopes: ['radius'] }, 'radius/m': { ...N(8), scopes: ['radius'] }, 'radius/l': { ...N(12), scopes: ['radius'] }, 'radius/full': { ...N(999), scopes: ['radius'] }, 'font/ui': { type: 'string', value: 'Noto Sans SC' }, 'font/mono': { type: 'string', value: 'JetBrains Mono' } })
await tools.set_variables({ themes: { Mode: ['Light', 'Dark'] }, variables: vars })
const S = (fontSize, fontWeight, lineHeight, fontFamily = '$font/ui') => ({ type: 'text', value: { fontFamily, fontSize, fontWeight, lineHeight } })
await tools.set_styles({ styles: {
  'Title': S(20, 700, 1.4), 'Heading': S(15, 700, 1.4), 'Body': S(13, 400, 1.55), 'Body strong': S(13, 500, 1.55),
  'Caption': S(12, 400, 1.5), 'Mono': S(12, 400, 1.5, '$font/mono'), 'Code': S(40, 500, 1.2, '$font/mono'), 'Board': S(18, 700, 1.4),
} })
