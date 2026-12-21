# Wire capture: the browser tile's DevTools pipe

Captured live against a real browser: Google Chrome on macOS, started
`--headless=new` with `--remote-debugging-pipe`, driven on 2026-12-04.
Source of truth for the order and shape of the messages the browser tile's
reader in `crates/view/src/browser/run/read.rs` depends on.

## Capture method

Two runs, each against a fresh profile, each opening `https://example.com/`.

- **The probe.** Commands written to the browser's descriptor 3, and every
  message read from descriptor 4. `>>` marks a command it sent, with its id.
  `<<` marks a message the browser sent, as JSON.
- **view's reader.** Every message view's own reader read. `IN` marks a
  message as the reader decoded it.

`crates/view/tests/browser_pipe.rs` reruns the reader against a fake browser
that answers in the order recorded here. It reports the start page before
the discovery reply, holds a small page hidden through
`Page.screencastVisibilityChanged`, and gives the host as the first title.

In the samples below a long id is cut to its first eight characters, the
browser context id is written `<context>`, an extension id is written
`<extension>`, and frame data is cut after its JPEG header. Nothing else is
changed.

## The start page is reported before the discovery reply

The browser opens a page for the `about:blank` it is started with, and
reports it as soon as `Target.setDiscoverTargets` turns discovery on, before
it answers that command.

```
>> 1 Target.setDiscoverTargets
>> 2 Browser.setDownloadBehavior
>> 3 Target.createTarget
<< {"method": "Target.targetCreated", "params": {"targetInfo": {"targetId": "CB045EE6", "type": "page", "title": "", "url": "about:blank", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"method": "Target.targetCreated", "params": {"targetInfo": {"targetId": "CDFB1358", "type": "browser_ui", "title": "", "url": "chrome://omnibox-popup.top-chrome/", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"id": 1, "result": {}}
<< {"id": 2, "result": {}}
<< {"method": "Target.targetCreated", "params": {"targetInfo": {"targetId": "3635D1C9", "type": "page", "title": "", "url": "about:blank", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"id": 3, "result": {"targetId": "3635D1C9"}}
```

view's reader saw the same order: the start page and the `browser_ui`
target, then the replies to its first two commands.

```
IN Event { method: "Target.targetCreated", session: None, params: RawValue({"targetInfo":{"targetId":"2D7EB34F","type":"page","title":"","url":"about:blank","attached":false,"canAccessOpener":false,"browserContextId":"<context>"}}) }
IN Event { method: "Target.targetCreated", session: None, params: RawValue({"targetInfo":{"targetId":"F854281B","type":"browser_ui","title":"","url":"chrome://omnibox-popup.top-chrome/","attached":false,"canAccessOpener":false,"browserContextId":"<context>"}}) }
IN Response { id: 1, result: RawValue({}) }
IN Response { id: 2, result: RawValue({}) }
```

Neither start page carried an `openerId`.

## Targets that are no page

Beside the pages, the browser reported targets of other types on the same
discovery stream: the omnibox popup, a service worker for each extension
the browser ships with, and a target that started as `other` and became a
`background_page`.

```
<< {"method": "Target.targetCreated", "params": {"targetInfo": {"targetId": "0595778E", "type": "service_worker", "title": "Service Worker chrome-extension://<extension>/thunk.js", "url": "chrome-extension://<extension>/thunk.js", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"method": "Target.targetCreated", "params": {"targetInfo": {"targetId": "B8C639E1", "type": "other", "title": "", "url": "", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"method": "Target.targetInfoChanged", "params": {"targetInfo": {"targetId": "B8C639E1", "type": "background_page", "title": "Chrome Web Store Payments", "url": "chrome-extension://<extension>/_generated_background_page.html", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
```

The probe saw four service workers and view's reader three. Some arrived
after the page was attached. The `background_page` target was destroyed
while the page was loaded.

```
<< {"method": "Target.targetDestroyed", "params": {"targetId": "B8C639E1"}}
```

## The attach event arrives before the attach reply

`Target.attachToTarget` is answered after the browser has already sent
`Target.attachedToTarget` for the same session.

```
>> 4 Target.attachToTarget
<< {"method": "Target.targetInfoChanged", "params": {"targetInfo": {"targetId": "3635D1C9", "type": "page", "title": "about:blank", "url": "about:blank", "attached": true, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"method": "Target.attachedToTarget", "params": {"sessionId": "10A9F4B9", "targetInfo": {"targetId": "3635D1C9", "type": "page", "title": "about:blank", "url": "about:blank", "attached": true, "canAccessOpener": false, "browserContextId": "<context>"}, "waitingForDebugger": false}}
<< {"id": 4, "result": {"sessionId": "10A9F4B9"}}
```

view's reader saw the same three messages in the same order.

## Replies on a session carry its `sessionId`

Every command sent on the page's session was answered with the session's
id beside the reply's own `id`. Replies to the session's commands came back
out of order: 7 and 8 before 5 and 6.

```
>> 5 Emulation.setDeviceMetricsOverride
>> 6 Page.enable
>> 7 Inspector.enable
>> 8 Page.startScreencast
>> 9 Page.navigate
<< {"id": 7, "result": {}, "sessionId": "10A9F4B9"}
<< {"method": "Page.screencastVisibilityChanged", "params": {"visible": true}, "sessionId": "10A9F4B9"}
<< {"id": 8, "result": {}, "sessionId": "10A9F4B9"}
<< {"method": "Page.frameStartedNavigating", "params": {"frameId": "3635D1C9", "url": "https://example.com/", "loaderId": "6CC1675F", "navigationType": "differentDocument"}, "sessionId": "10A9F4B9"}
<< {"method": "Page.frameStartedLoading", "params": {"frameId": "3635D1C9"}, "sessionId": "10A9F4B9"}
<< {"id": 5, "result": {}, "sessionId": "10A9F4B9"}
<< {"id": 6, "result": {}, "sessionId": "10A9F4B9"}
```

In this capture the navigation went out before the reply to `Page.enable`
and still reported its commit. On Chrome 159 on Linux, a run that
committed before that reply sent no `Page.frameNavigated`. A run on the
hosted ubuntu-latest runner sent no load event either. view sends the
first `Page.navigate` once `Page.enable` is answered, to the address asked
for last while it waited.

The reply to `Page.navigate` names the frame and says whether the
navigation is a download.

```
<< {"id": 9, "result": {"frameId": "3635D1C9", "loaderId": "6CC1675F", "isDownload": false}, "sessionId": "10A9F4B9"}
```

## `screencastVisibilityChanged`

The probe's page was reported visible twice: once after `Inspector.enable`
and once after the navigation committed.

```
<< {"method": "Page.screencastVisibilityChanged", "params": {"visible": true}, "sessionId": "10A9F4B9"}
```

In view's run the page was reported hidden, and no `Page.screencastFrame`
arrived before the run closed.

```
IN Event { method: "Page.screencastVisibilityChanged", session: Some("AC84DFFC"), params: RawValue({"visible":false}) }
```

## Frame metadata

Each frame carries base64 JPEG data, the metadata of the page it was drawn
from, and a numeric `sessionId` inside its `params`. That number is the one
`Page.screencastFrameAck` returns. The string `sessionId` beside `params`
is the page's session.

```
<< {"method": "Page.screencastFrame", "params": {"data": "/9j/4AAQSkZJRgABAQAA...", "metadata": {"offsetTop": 0, "pageScaleFactor": 1, "deviceWidth": 800, "deviceHeight": 600, "scrollOffsetX": 0, "scrollOffsetY": 0, "timestamp": 1796429963.494721, "monotonicTimestamp": 199580.494094}, "sessionId": 1}, "sessionId": "10A9F4B9"}
```

Three frames arrived, each with `"sessionId": 1`, before the probe sent
any acknowledgement. The data ran from 4180 to 49392 base64 characters.

```
>> 10 Page.screencastFrameAck
>> 11 Page.screencastFrameAck
>> 12 Page.screencastFrameAck
<< {"id": 10, "result": {}, "sessionId": "10A9F4B9"}
<< {"id": 11, "result": {}, "sessionId": "10A9F4B9"}
<< {"id": 12, "result": {}, "sessionId": "10A9F4B9"}
```

## The host is the first title

While the page loaded, `Target.targetInfoChanged` named the page's host as
its title. The document's own title, `Example Domain`, was reported only in
the `targetInfoChanged` sent while the page closed. Both runs show this.

```
<< {"method": "Target.targetInfoChanged", "params": {"targetInfo": {"targetId": "3635D1C9", "type": "page", "title": "example.com", "url": "https://example.com/", "attached": true, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"method": "Page.domContentEventFired", "params": {"timestamp": 199580.647604}, "sessionId": "10A9F4B9"}
<< {"method": "Page.loadEventFired", "params": {"timestamp": 199580.647706}, "sessionId": "10A9F4B9"}
```

## The isolated world

`Page.createIsolatedWorld` answered with an execution context id, and a
`Runtime.evaluate` in it answered with its value inline. On `example.com`
the probe's expression returned one rectangle. view's reader got an
execution context id of 3 as well, and an empty array from its evaluate.

```
>> 14 Page.createIsolatedWorld
<< {"id": 14, "result": {"executionContextId": 3}, "sessionId": "10A9F4B9"}
>> 15 Runtime.evaluate
<< {"id": 15, "result": {"result": {"type": "object", "value": [[359, 690.03125, 82, 18]]}}, "sessionId": "10A9F4B9"}
```

```
IN Response { id: 11, result: RawValue({"executionContextId":3}) }
IN Response { id: 12, result: RawValue({"result":{"type":"object","value":[]}}) }
```

## `Inspector.detached` at close

`Browser.close` was answered first. Then the page's session reported
`Inspector.detached`, the page was reported detached with its real title,
and the targets were destroyed before the pipe closed.

```
>> 16 Browser.close
<< {"id": 16, "result": {}}
<< {"method": "Inspector.detached", "params": {"reason": "Render process gone."}, "sessionId": "10A9F4B9"}
<< {"method": "Target.targetInfoChanged", "params": {"targetInfo": {"targetId": "3635D1C9", "type": "page", "title": "Example Domain", "url": "https://example.com/", "attached": false, "canAccessOpener": false, "browserContextId": "<context>"}}}
<< {"method": "Target.detachedFromTarget", "params": {"sessionId": "10A9F4B9", "targetId": "3635D1C9"}}
<< {"method": "Target.targetDestroyed", "params": {"targetId": "3635D1C9"}}
<< {"method": "Target.targetDestroyed", "params": {"targetId": "CB045EE6"}}
<< {"method": "Target.targetDestroyed", "params": {"targetId": "CDFB1358"}}
<< EOF
```

view's reader ended its run at `Target.detachedFromTarget`:

```
IN Event { method: "Target.detachedFromTarget", session: None, params: RawValue({"sessionId":"AC84DFFC","targetId":"B98B5611"}) }
END The browser closed the page.
```

## What the code relies on

| fact | what the reader does |
| --- | --- |
| the start page is reported before the reply to `Target.setDiscoverTargets` | it attaches to the first `page` target at `about:blank` with no `openerId`, and creates a page only when the reply comes with none reported |
| targets of other types share the discovery stream | it reads `type` and takes only `page` targets |
| `Target.attachedToTarget` comes before the attach reply | it takes the session id from the reply to its own `Target.attachToTarget` |
| a reply on a session carries `sessionId` | it matches replies by `id`, and events by the page's session |
| replies on a session can come out of order | it keeps each pending command by its id |
| a navigation that commits before the reply to `Page.enable` can send no `Page.frameNavigated`, and on the hosted runner no load event either | it sends the first `Page.navigate` once `Page.enable` is answered, to the address asked for last while it waited |
| the first title is the host | it takes a title equal to the address, the address without its scheme, or the host as a placeholder, and asks `Page.getNavigationHistory` for the title on each load event |
| `Page.screencastVisibilityChanged` can report the page hidden | the tile says the browser is not drawing the page while no frame has arrived |
| a frame's ack id is the number inside `params` | it acknowledges each frame with that number |
| `Target.detachedFromTarget` closes the session at the end | it ends the run, with the reason `The browser closed the page.` |
