const FILL = 'fill_container', HUG = 'fit_content'
const c = k => '$color/' + k
const T = (content, style = 'Body', fill = 'text/primary', x = {}) => ({ type: 'text', name: x.name || String(content).slice(0, 16), content, styleRefs: { text: style }, fill: c(fill), textGrowth: 'auto', ...x })
const P = (content, style = 'Body', fill = 'text/secondary', x = {}) => T(content, style, fill, { textGrowth: 'fixed-width', width: FILL, ...x })
const I = (icon, size = 16, fill = 'text/primary', x = {}) => ({ type: 'icon', library: 'lucide', icon, name: 'icon ' + icon, width: size, height: size, fill: c(fill), ...x })
const F = (name, layout, children, x = {}) => ({ type: 'frame', name, layout, children, ...x })
const H = (name, children, x = {}) => F(name, 'horizontal', children, { alignItems: 'center', width: HUG, height: HUG, ...x })
const V = (name, children, x = {}) => F(name, 'vertical', children, { width: FILL, height: HUG, ...x })
const R = (ref, propValues, x = {}) => ({ type: 'ref', ref, name: x.name || ref, ...(propValues ? { propValues } : {}), ...x })
const line = (x = {}) => ({ type: 'rectangle', name: 'line', width: FILL, height: 1, fill: c('line/default'), ...x })
const border = (k = 'line/default') => ({ stroke: c(k), strokeWidth: 1, strokeAlignment: 'inner' })
const Btn = (kind, label, id) => R('btn-' + kind, { Label: label }, { name: label, ...(id ? { id } : {}) })
