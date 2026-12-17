// The command opens a window that can be found by its title.
chrome.commands.onCommand.addListener((command) => {
    chrome.windows.create({ url: `data:text/html,<title>command ${command}</title>` });
});
