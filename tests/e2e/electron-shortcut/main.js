// An Electron app with a global shortcut. Every press opens a window with a number as its title.
const { app, BrowserWindow, globalShortcut } = require('electron');
let presses = 0;
const open = (title) => new BrowserWindow({ title, width: 300, height: 200 });
app.whenReady().then(() => {
    open('electron app');
    const registered = globalShortcut.register('CommandOrControl+Shift+8', () => open(`press ${++presses}`));
    console.log('registered', registered, process.versions.electron, process.versions.chrome);
});
