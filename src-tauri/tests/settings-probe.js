(() => {
  const form = document.getElementById('settings-form');
  const save = document.getElementById('save');
  if (!form || form.hidden || form.dataset.probed || document.documentElement.lang !== 'zh-CN') {
    return;
  }
  form.dataset.probed = 'true';
  const display = document.getElementById('display-choice');
  display.value = (display.options[3] ?? display.options[2]).value;
  for (const [id, value] of [
    ['edge-width', '14'], ['enter-delay', '350'], ['leave-delay', '800'],
    ['animation-duration', '320'], ['toggle-modifiers', '3'], ['toggle-key', '121'],
  ]) {
    document.getElementById(id).value = value;
  }
  document.getElementById('auto-hide').checked = false;
  document.getElementById('animation').checked = false;
  document.getElementById('pinned').checked = true;
  form.dispatchEvent(new Event('input', { bubbles: true }));
  form.requestSubmit(save);
})();
