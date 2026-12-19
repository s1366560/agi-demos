// Each test client has one trusted top-level window and its own Chromium profile.
// Only the test host lifecycle is external so both clients can share it.
const { app, BrowserWindow, session } = require('electron');
const {
  buildTrustedOrigins,
  shouldInjectIpcSecret,
  stripHeaderCaseInsensitive,
} = require('../../../apps/desktop/dist/securityGuards.js');
const secret = process.env.AGISTACK_IPC_SECRET;
delete process.env.AGISTACK_IPC_SECRET;
const url = new URL(process.env.TEST_HOST_URL);
if (!secret || url.hostname !== '127.0.0.1' || url.protocol !== 'http:') process.exit(1);
const trusted = buildTrustedOrigins(url.origin);
app.whenReady().then(async () => {
  const win = new BrowserWindow({
    width: 1380,
    height: 900,
    webPreferences: { sandbox: true, nodeIntegration: false, contextIsolation: true },
  });
  win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  win.webContents.on('will-navigate', (event) => event.preventDefault());
  const urls = [url.origin + '/*', 'ws://' + url.host + '/*'];
  session.defaultSession.webRequest.onBeforeSendHeaders({ urls }, (details, callback) => {
    const headers = stripHeaderCaseInsensitive(details.requestHeaders, 'x-agistack-ipc-secret');
    if (
      !win.isDestroyed() &&
      shouldInjectIpcSecret(
        details,
        {
          destroyed: false,
          webContentsId: win.webContents.id,
          mainFrame: win.webContents.mainFrame,
        },
        trusted,
      )
    )
      headers['X-AgiStack-IPC-Secret'] = secret;
    callback({ requestHeaders: headers });
  });
  await win.loadURL(url.origin);
});
