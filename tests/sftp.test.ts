import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushSync, mount, tick, unmount } from 'svelte';
import App from '../src/App.svelte';
import { api } from '../src/lib/api';

vi.mock('../src/lib/api', async (original) => {
  const module = await original<typeof import('../src/lib/api')>();
  return { ...module, desktop: true, api: { ...module.api, info: async () => ({ ...await module.api.info(), platform: 'linux' }), connectSftp: vi.fn() } };
});
let host: HTMLDivElement;
let app: ReturnType<typeof mount>;
beforeEach(async () => {
  localStorage.clear();
  vi.mocked(api.connectSftp).mockReset();
  host = document.createElement('div');
  document.body.append(host);
  app = mount(App, { target: host });
  flushSync();
  await vi.waitFor(() => expect(host.querySelectorAll('.file-card')).toHaveLength(10));
});
afterEach(async () => { await unmount(app); host.remove(); });
function openDialog() {
  [...host.querySelectorAll('button')].find((button) => button.textContent?.includes('连接 SFTP 服务器'))!.click();
  return host.querySelector<HTMLDialogElement>('[aria-labelledby="sftp-title"]')!;
}

it('saves successful credentials, restores them after reopening the app and deletes them', async () => {
  vi.mocked(api.connectSftp).mockResolvedValue('/home/pudding/Documents');
  let dialog = openDialog();
  const inputs = dialog.querySelectorAll<HTMLInputElement>('input');
  for (const [i, value] of ['sftp://server/path', 'alice', 'secret'].entries()) {
    inputs[i].value = value;
    inputs[i].dispatchEvent(new Event('input', { bubbles: true }));
  }
  await tick();
  dialog.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  await vi.waitFor(() => expect(localStorage.getItem('pudding.sftpHistory')).toContain('secret'));
  await unmount(app);
  app = mount(App, { target: host });
  await vi.waitFor(() => expect([...host.querySelectorAll('button')].find((button) => button.textContent?.includes('连接 SFTP 服务器'))?.disabled).toBe(false));
  dialog = openDialog();
  [...dialog.querySelectorAll('button')].find((button) => button.textContent?.includes('alice · sftp://server/path'))!.click();
  await tick();
  expect([...dialog.querySelectorAll('input')].map((input) => input.value)).toEqual(['sftp://server/path', 'alice', 'secret']);
  dialog.querySelector<HTMLButtonElement>('[aria-label^="删除 SFTP 历史"]')!.click();
  expect(localStorage.getItem('pudding.sftpHistory')).toBe('[]');
});

it('does not save credentials when a connection fails', async () => {
  vi.mocked(api.connectSftp).mockRejectedValue(new Error('连接失败'));
  const dialog = openDialog();
  const inputs = dialog.querySelectorAll<HTMLInputElement>('input');
  for (const [i, value] of ['sftp://server', 'alice', 'secret'].entries()) {
    inputs[i].value = value;
    inputs[i].dispatchEvent(new Event('input', { bubbles: true }));
  }
  await tick();
  dialog.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  await vi.waitFor(() => expect(dialog.textContent).toContain('连接失败'));
  expect(localStorage.getItem('pudding.sftpHistory')).toBeNull();
});
