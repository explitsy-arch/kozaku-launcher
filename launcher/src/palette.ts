import type { BackendPresetId, PresetId, Theme, Values } from './types'

export interface ThemeTokenMeta {
  key: string
  label: string
  group: 'core' | 'detail'
}

export interface PalettePreset {
  id: PresetId
  backendPreset: BackendPresetId
  name: string
  tagline: string
  scheme: 'dark' | 'light'
  tokens: Record<string, string>
}

export const THEME_TOKENS: ThemeTokenMeta[] = [
  { key: 'bg', label: 'Base', group: 'core' },
  { key: 'surface', label: 'Surface', group: 'core' },
  { key: 'fg', label: 'Text', group: 'core' },
  { key: 'accent', label: 'Accent', group: 'core' },
  { key: 'bg-elevated', label: 'Panel', group: 'detail' },
  { key: 'surface-hover', label: 'Surface Hover', group: 'detail' },
  { key: 'border', label: 'Hairline', group: 'detail' },
  { key: 'border-strong', label: 'Strong Border', group: 'detail' },
  { key: 'fg-muted', label: 'Muted Text', group: 'detail' },
  { key: 'fg-subtle', label: 'Subtle Text', group: 'detail' },
  { key: 'accent-fg', label: 'Accent Text', group: 'detail' },
  { key: 'ok', label: 'Ready / OK', group: 'detail' },
  { key: 'warn', label: 'Caution', group: 'detail' },
  { key: 'danger', label: 'Error', group: 'detail' },
]

export const CORE_TOKEN_KEYS = ['bg', 'surface', 'fg', 'accent'] as const

export const PALETTE_PRESETS: PalettePreset[] = [
  {
    id: 'ink',
    backendPreset: 'obsidian',
    name: 'Black & White',
    tagline: 'Pure high-contrast B&W',
    scheme: 'dark',
    tokens: {
      bg: '#000000',
      'bg-elevated': '#080808',
      surface: '#111111',
      'surface-hover': '#1d1d1d',
      border: '#2c2c2c',
      'border-strong': '#686868',
      fg: '#ffffff',
      'fg-muted': '#c2c2c2',
      'fg-subtle': '#808080',
      accent: '#ffffff',
      'accent-fg': '#000000',
      ok: '#ffffff',
      warn: '#b8b8b8',
      danger: '#ffffff',
    },
  },
  {
    // KOZAKU: navy and blue.
    id: 'blue',
    backendPreset: 'obsidian',
    name: 'Blue',
    tagline: 'Deep navy with bright blue and white',
    scheme: 'dark',
    tokens: {
      bg: '#0a1020',
      'bg-elevated': '#0f1729',
      surface: '#152036',
      'surface-hover': '#1d2b47',
      border: '#22314f',
      'border-strong': '#3a5080',
      fg: '#f2f6ff',
      'fg-muted': '#a9b8d6',
      'fg-subtle': '#6f7fa3',
      accent: '#5b9dff',
      'accent-fg': '#06122a',
      ok: '#4ade80',
      warn: '#fcd34d',
      danger: '#fb7185',
    },
  },
  {
    // KOZAKU: Vice City sunset. Stored like Ink: an obsidian base with every color set.
    id: 'vice',
    backendPreset: 'obsidian',
    name: 'Vice Sunset',
    tagline: 'Neon pink, sunset orange & ocean teal on night purple',
    scheme: 'dark',
    tokens: {
      bg: '#0e0a1c',
      'bg-elevated': '#151029',
      surface: '#1d1636',
      'surface-hover': '#281e48',
      border: '#2e2350',
      'border-strong': '#4a3a7a',
      fg: '#fff4fa',
      'fg-muted': '#c7b2de',
      'fg-subtle': '#8a76a8',
      accent: '#ff3d8b',
      'accent-fg': '#1a0011',
      ok: '#2de2c8',
      warn: '#ffa53d',
      danger: '#ff5470',
    },
  },
]

/** Every preset is kept as an obsidian base plus a full color set. */
const COLOR_ONLY: PresetId[] = ['ink', 'blue', 'vice']

const HEX_RE = /^#[\da-f]{6}$/i

export function isValidHex(value: string): boolean {
  return HEX_RE.test(value.trim())
}

export function normalizeHex(value: string): string {
  return value.trim().toLowerCase()
}

export function getPreset(id: PresetId): PalettePreset {
  return PALETTE_PRESETS.find(preset => preset.id === id) ?? PALETTE_PRESETS[0]
}


function matchesPresetColors(colors: Values, preset: PalettePreset): boolean {
  return THEME_TOKENS.every(({ key }) => {
    const actual = colors[key]
    return typeof actual === 'string' && actual.toLowerCase() === preset.tokens[key].toLowerCase()
  })
}

export function detectActivePreset(theme: Theme): PresetId {
  if (theme.preset === 'obsidian') {
    for (const id of COLOR_ONLY) {
      if (matchesPresetColors(theme.colors, getPreset(id))) return id
    }
  }
  return 'ink'
}

export function hasCustomTokenOverrides(theme: Theme): boolean {
  const active = detectActivePreset(theme)
  if (!Object.keys(theme.colors).length) return false
  return !(theme.preset === 'obsidian' && matchesPresetColors(theme.colors, getPreset(active)))
}

export function buildThemeForPreset(id: PresetId): Theme {
  const preset = getPreset(id)
  if (COLOR_ONLY.includes(id)) {
    return {
      preset: preset.backendPreset,
      colors: { ...preset.tokens },
    }
  }
  return {
    preset: preset.backendPreset,
    colors: {},
  }
}

export function resolveEffectiveTokens(theme: Theme): Record<string, string> {
  const active = detectActivePreset(theme)
  const base = getPreset(active).tokens
  const resolved: Record<string, string> = { ...base }
  for (const { key } of THEME_TOKENS) {
    const override = theme.colors[key]
    if (override && isValidHex(override)) {
      resolved[key] = normalizeHex(override)
    }
  }
  return resolved
}

export function contrastInkForHex(hex: string): string {
  const clean = hex.replace('#', '')
  const r = Number.parseInt(clean.slice(0, 2), 16)
  const g = Number.parseInt(clean.slice(2, 4), 16)
  const b = Number.parseInt(clean.slice(4, 6), 16)
  const luminance = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255
  return luminance > 0.54 ? '#0c0c0c' : '#ffffff'
}

export function applyThemeToDocument(theme: Theme): void {
  const root = document.documentElement
  const active = detectActivePreset(theme)
  root.dataset.theme = active
  const resolved = resolveEffectiveTokens(theme)
  for (const { key } of THEME_TOKENS) {
    const custom = theme.colors[key]
    if (custom && isValidHex(custom)) {
      root.style.setProperty('--' + key, normalizeHex(custom))
    } else if (active === 'ink') {
      root.style.setProperty('--' + key, resolved[key])
    } else {
      root.style.removeProperty('--' + key)
    }
  }
}

export function formatCssTokensSnippet(theme: Theme): string {
  const active = getPreset(detectActivePreset(theme))
  const resolved = resolveEffectiveTokens(theme)
  const lines = THEME_TOKENS.map(({ key }) => `  --${key}: ${resolved[key]};`)
  return `/* VODKA Launcher — ${active.name} Palette */\n:root {\n  color-scheme: ${active.scheme};\n${lines.join('\n')}\n}\n`
}
