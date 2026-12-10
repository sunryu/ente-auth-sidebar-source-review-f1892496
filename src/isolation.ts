import { invoke } from '@tauri-apps/api/core';

const status = document.querySelector('#status');

const verifyIsolation = async () => {
  const permitted = await invoke('settings_read').then(() => true, () => false);
  if (permitted) throw new Error('The isolation fixture could read settings.');
  return invoke<string>('isolation_ping');
};

void verifyIsolation().then(
  (reply) => {
    if (status) status.textContent = reply;
  },
  () => {
    if (status) status.textContent = '本地 IPC 验证失败。';
  },
);
