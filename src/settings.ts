import { invoke } from '@tauri-apps/api/core';

type Shortcut = { modifiers: number; key: number };
type DisplayChoice = { mode: 'primary' | 'cursor' } | { mode: 'specific'; id: string };
type Display = { id: string; name: string; number: string; primary: boolean; width: number; height: number };
type Preferences = {
  display: DisplayChoice;
  edgeWidth: number;
  enterDelay: number;
  behavior: { pinned: boolean; autoHide: boolean; animated: boolean; leaveDelay: number; animationDuration: number };
  shortcuts: [Shortcut | null, Shortcut | null];
};
type Snapshot = {
  preferences: Preferences;
  defaults: Preferences;
  revision: number;
  registered: [boolean, boolean];
  language: string;
  startup: boolean | null;
  displays: Display[];
  activeDisplay: string | null;
};

const en = {
  title: 'Sidebar settings', description: 'Customize how the sidebar opens, hides, and responds to shortcuts.',
  displayHeading: 'Display', displayLabel: 'Show sidebar on',
  primaryDisplay: 'Primary display', cursorDisplay: 'Display under the pointer', screen: 'Display',
  displayHint: 'The trigger follows the pointer while the sidebar is docked and hidden.',
  disconnected: 'Saved display (disconnected)', using: 'In use',
  fallback: 'The saved display is disconnected. The sidebar has moved to the primary display.',
  display: 'Choose an available display mode.',
  edge: 'Edge and timing', width: 'Trigger width', enter: 'Open delay', leave: 'Hide delay',
  autoHide: 'Auto-hide when the pointer leaves', pinned: 'Pin the sidebar',
  animationHeading: 'Animation', animated: 'Slide when opening or hiding', duration: 'Duration',
  shortcuts: 'Global shortcuts', toggleKey: 'Show or hide', pinKey: 'Toggle pinned mode', off: 'Off',
  toggleModifiers: 'Show or hide modifiers', pinModifiers: 'Pin modifiers',
  startupHeading: 'Windows startup', startup: 'Start when I sign in to Windows',
  startupNote: 'This change is saved immediately.',
  defaults: 'Restore defaults', save: 'Save changes', reload: 'Reload saved settings', retry: 'Try again',
  saved: 'Settings saved.', previewDefaults: 'Default values loaded. Save changes to apply them.',
  range: 'Check the highlighted values and their allowed ranges.', shortcut: 'Choose a supported key combination.',
  duplicate: 'Choose different shortcuts for the two actions.',
  toggle_conflict: 'Windows could not register the show or hide shortcut. Choose another combination.',
  pin_conflict: 'Windows could not register the pin shortcut. Choose another combination.',
  stale: 'A setting changed from the tray or a shortcut. Reload the saved settings before editing again.',
  write: 'Could not save the settings file. Your previous settings are still active.',
  startupError: 'Could not change Windows startup.', unavailable: 'Could not load sidebar settings.',
  toggleUnavailable: 'The show or hide shortcut is unavailable.',
  pinUnavailable: 'The pin shortcut is unavailable.',
};

const zh: typeof en = {
  title: '侧栏设置', description: '调整侧栏的展开、收回和快捷键。',
  displayHeading: '显示器', displayLabel: '侧栏显示位置',
  primaryDisplay: '主显示器', cursorDisplay: '鼠标所在的显示器', screen: '显示器',
  displayHint: '侧栏吸附并收起时，触发条会跟随鼠标切换屏幕。',
  disconnected: '已保存的显示器（未连接）', using: '当前使用',
  fallback: '已保存的显示器未连接，侧栏已移到主显示器。',
  display: '请选择可用的显示器模式。',
  edge: '触发条与延迟', width: '触发条宽度', enter: '展开延迟', leave: '收回延迟',
  autoHide: '鼠标离开时自动收回', pinned: '固定侧栏',
  animationHeading: '动画', animated: '展开和收回时滑动', duration: '持续时间',
  shortcuts: '全局快捷键', toggleKey: '显示或隐藏', pinKey: '切换固定模式', off: '关闭',
  toggleModifiers: '显示或隐藏的修饰键', pinModifiers: '切换固定模式的修饰键',
  startupHeading: 'Windows 启动', startup: '登录 Windows 时启动',
  startupNote: '此项更改立即保存。',
  defaults: '恢复默认值', save: '保存更改', reload: '重新加载已保存设置', retry: '重试',
  saved: '设置已保存。', previewDefaults: '已填入默认值，保存后生效。',
  range: '请检查输入值和允许的范围。', shortcut: '请选择支持的按键组合。',
  duplicate: '两个操作需要使用不同的快捷键。',
  toggle_conflict: 'Windows 无法注册显示或隐藏快捷键，请换一组组合键。',
  pin_conflict: 'Windows 无法注册固定快捷键，请换一组组合键。',
  stale: '设置已通过托盘或快捷键更改。请重新加载后再编辑。',
  write: '无法写入设置文件，先前保存的设置仍然生效。',
  startupError: '无法更改 Windows 启动设置。', unavailable: '无法读取侧栏设置。',
  toggleUnavailable: '显示或隐藏快捷键当前不可用。',
  pinUnavailable: '固定快捷键当前不可用。',
};

const get = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const form = get<HTMLFormElement>('settings-form');
const displayChoice = get<HTMLSelectElement>('display-choice');
const displayStatus = get('display-status');
const displayHint = get('display-hint');
const edgeWidth = get<HTMLInputElement>('edge-width');
const enterDelay = get<HTMLInputElement>('enter-delay');
const leaveDelay = get<HTMLInputElement>('leave-delay');
const duration = get<HTMLInputElement>('animation-duration');
const autoHide = get<HTMLInputElement>('auto-hide');
const pinned = get<HTMLInputElement>('pinned');
const animated = get<HTMLInputElement>('animation');
const startup = get<HTMLInputElement>('startup');
const defaults = get<HTMLButtonElement>('defaults');
const save = get<HTMLButtonElement>('save');
const reload = get<HTMLButtonElement>('reload');
const retry = get<HTMLButtonElement>('retry');
const status = get('status');
const loading = get('loading');
const shortcutStatus = get('shortcut-status');
const shortcutInputs = ['toggle', 'pin'].map((action) => ({
  modifiers: get<HTMLSelectElement>(`${action}-modifiers`),
  key: get<HTMLSelectElement>(`${action}-key`),
}));

let snapshot: Snapshot | undefined;
let copy = en;
let busy = false;
let displayReading = false;
let displayOptionsKey = '';

function localize(language: string) {
  copy = language === 'zh-CN' ? zh : en;
  document.documentElement.lang = language;
  document.title = `Ente Auth Sidebar · ${copy.title}`;
  document.querySelectorAll<HTMLElement>('[data-text]').forEach((label) => {
    label.textContent = copy[label.dataset.text as keyof typeof en];
  });
  shortcutInputs.forEach(({ modifiers, key }, index) => {
    modifiers.setAttribute('aria-label', index === 0 ? copy.toggleModifiers : copy.pinModifiers);
    modifiers.replaceChildren(
      ...[[2, 'Ctrl'], [1, 'Alt'], [3, 'Ctrl + Alt'], [6, 'Ctrl + Shift'], [5, 'Alt + Shift'], [7, 'Ctrl + Alt + Shift']]
        .map(([value, label]) => new Option(String(label), String(value))),
    );
    key.replaceChildren(new Option(copy.off, ''),
      ...Array.from('ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789', (letter) => new Option(letter, String(letter.charCodeAt(0)))),
      ...Array.from({ length: 11 }, (_, index) => new Option(`F${index + 1}`, String(112 + index))),
    );
  });
}

function readForm(): Preferences {
  return {
    display: displayChoice.value === 'primary' || displayChoice.value === 'cursor'
      ? { mode: displayChoice.value } : { mode: 'specific', id: displayChoice.value },
    edgeWidth: edgeWidth.valueAsNumber, enterDelay: enterDelay.valueAsNumber,
    behavior: {
      pinned: pinned.checked, autoHide: autoHide.checked, animated: animated.checked,
      leaveDelay: leaveDelay.valueAsNumber, animationDuration: duration.valueAsNumber,
    },
    shortcuts: shortcutInputs.map(({ modifiers, key }) =>
      key.value ? { modifiers: Number(modifiers.value), key: Number(key.value) } : null,
    ) as Preferences['shortcuts'],
  };
}

function displayLabel(screen: Display) {
  const name = screen.name ? ` · ${screen.name}` : '';
  return `${copy.screen} ${screen.number}${name} · ${screen.width} × ${screen.height}`;
}

function refreshDisplayOptions(data: Snapshot, selection: string) {
  const available = data.displays.some((screen) => screen.id === selection);
  const missing = selection !== 'primary' && selection !== 'cursor' && !available;
  const key = JSON.stringify([data.language, data.displays, missing ? selection : '']);
  if (key !== displayOptionsKey) {
    displayOptionsKey = key;
    displayChoice.replaceChildren(
      new Option(copy.primaryDisplay, 'primary'),
      new Option(copy.cursorDisplay, 'cursor'),
      ...data.displays.map((screen) => new Option(
        `${displayLabel(screen)}${screen.primary ? ` (${copy.primaryDisplay})` : ''}`, screen.id,
      )),
    );
    if (missing) displayChoice.add(new Option(copy.disconnected, selection));
  }
  if (displayChoice.value !== selection) displayChoice.value = selection;
  displayHint.hidden = selection !== 'cursor';
  const configured = data.preferences.display;
  const fallback = configured.mode === 'specific' && !data.displays.some((screen) => screen.id === configured.id);
  const active = data.displays.find((screen) => screen.id === data.activeDisplay);
  const status = fallback ? copy.fallback : active ? `${copy.using} · ${displayLabel(active)}` : '';
  if (displayStatus.textContent !== status) displayStatus.textContent = status;
}

function fill(preferences: Preferences) {
  const choice = preferences.display;
  if (snapshot) refreshDisplayOptions(snapshot, choice.mode === 'specific' ? choice.id : choice.mode);
  edgeWidth.valueAsNumber = preferences.edgeWidth;
  enterDelay.valueAsNumber = preferences.enterDelay;
  leaveDelay.valueAsNumber = preferences.behavior.leaveDelay;
  duration.valueAsNumber = preferences.behavior.animationDuration;
  pinned.checked = preferences.behavior.pinned;
  autoHide.checked = preferences.behavior.autoHide;
  animated.checked = preferences.behavior.animated;
  shortcutInputs.forEach(({ modifiers, key }, index) => {
    const shortcut = preferences.shortcuts[index];
    modifiers.value = String(shortcut?.modifiers ?? 3);
    key.value = shortcut ? String(shortcut.key) : '';
  });
}

function changed() {
  return Boolean(snapshot && JSON.stringify(snapshot.preferences) !== JSON.stringify(readForm()));
}

function refreshControls() {
  displayChoice.disabled = busy;
  [edgeWidth, enterDelay, leaveDelay, autoHide, pinned, animated].forEach((input) => {
    input.disabled = busy;
  });
  duration.disabled = busy || !animated.checked;
  const milliseconds = duration.valueAsNumber;
  if (!animated.checked && snapshot && (!Number.isInteger(milliseconds) || milliseconds < 50 || milliseconds > 1000)) {
    duration.valueAsNumber = snapshot.preferences.behavior.animationDuration;
  }
  shortcutInputs.forEach(({ modifiers, key }) => {
    key.disabled = busy;
    modifiers.disabled = busy || !key.value;
  });
  save.disabled = busy || !changed();
  defaults.disabled = busy;
  startup.disabled = busy;
}

function notify(message = '', error = false) {
  status.textContent = message;
  status.classList.toggle('error', error);
}

function accept(result: Snapshot) {
  if (document.documentElement.lang !== result.language || !snapshot) localize(result.language);
  snapshot = result;
  fill(result.preferences);
  const unavailable = result.preferences.shortcuts.map((shortcut, index) => shortcut && !result.registered[index]
    ? (index === 0 ? copy.toggleUnavailable : copy.pinUnavailable) : '').filter(Boolean);
  shortcutStatus.textContent = unavailable.join(' ');
  shortcutStatus.hidden = unavailable.length === 0;
  get('startup-section').hidden = result.startup === null;
  startup.checked = result.startup === true;
  loading.hidden = true;
  retry.hidden = true;
  reload.hidden = true;
  form.hidden = false;
}

async function load() {
  if (busy) return;
  busy = true;
  refreshControls();
  try {
    accept(await invoke<Snapshot>('settings_read'));
  } catch {
    if (snapshot) notify(copy.unavailable, true);
    else {
      loading.textContent = copy.unavailable;
      retry.hidden = false;
    }
  } finally {
    busy = false;
    refreshControls();
  }
}

form.addEventListener('input', () => { notify(); refreshControls(); });
displayChoice.addEventListener('change', () => {
  if (snapshot) refreshDisplayOptions(snapshot, displayChoice.value);
});
form.addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!snapshot || busy) return;
  if (!form.reportValidity()) return;
  const preferences = readForm();
  busy = true;
  refreshControls();
  try {
    accept(await invoke<Snapshot>('settings_save', { preferences, revision: snapshot.revision }));
    notify(copy.saved);
  } catch (error) {
    const key = typeof error === 'string' ? error as keyof typeof en : 'unavailable';
    notify(Object.hasOwn(copy, key) ? copy[key] : copy.unavailable, true);
    reload.hidden = key !== 'stale';
  } finally {
    busy = false;
    refreshControls();
  }
});

startup.addEventListener('change', async () => {
  if (!snapshot || busy) return;
  busy = true;
  refreshControls();
  try {
    snapshot.startup = await invoke<boolean>('settings_set_startup', { enabled: startup.checked });
    notify(copy.saved);
  } catch {
    startup.checked = snapshot.startup === true;
    notify(copy.startupError, true);
  } finally {
    busy = false;
    refreshControls();
  }
});

defaults.addEventListener('click', () => {
  if (!snapshot) return;
  fill(snapshot.defaults);
  refreshControls();
  if (changed()) notify(copy.previewDefaults);
});
reload.addEventListener('click', () => { notify(); void load(); });
retry.addEventListener('click', () => { void load(); });
window.addEventListener('focus', () => {
  if (snapshot && !changed()) void load();
});
window.setInterval(async () => {
  if (!snapshot || busy || displayReading || document.hidden || document.activeElement === displayChoice) return;
  displayReading = true;
  try {
    const latest = await invoke<Snapshot>('settings_read');
    if (snapshot && !busy) {
      snapshot.displays = latest.displays;
      snapshot.activeDisplay = latest.activeDisplay;
      refreshDisplayOptions(snapshot, displayChoice.value);
    }
  } catch {
    // Keep the previous list until the next successful refresh.
  } finally {
    displayReading = false;
  }
}, 1500);

void load();
