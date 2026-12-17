# ri3 is an i3 rewrite to rust with extra features

## Decisions

1.  The basic UX is the same as in i3. It is to be as easy to migrate from i3 as possible.
2.  When sharing a screen in Chromium for a Google Meet or something similar I can also select window groups instead of only window or an entire screen.
3.  ri3 exposes CLI Computer Use API for AI Agents allowing them to work in dedicated workspaces without interrupting the user. Multiple Agents can also work in parallel. Workspaces are numbered just like in i3 but can also be named by the agents so they are easy to recognize and hop into. Remember to properly isolate them so a popup window in one of them stays within that workspace without interrupting the other users.

## Local development setup

1. During development use docker for end to end testing to avoid polluting the host system. You can forward xorg from docker etc.
2. For reference feel free to clone i3 git@github.com:i3/i3.git into the ./i3 dir which is .gitignored
