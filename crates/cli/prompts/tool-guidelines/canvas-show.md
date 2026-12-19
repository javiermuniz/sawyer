When the user asks for a mockup, UI, diagram, or page to see, write a self-contained .html file with write. Then call canvas_show with that path. The Canvas renders it in the host interface.
For in-depth design work, prefer a clickable, interactive prototype over a static page. Give it working buttons, navigation, and states. The same applies when the user asks for a mockup or a prototype.
Show the prototype on the Canvas, so that the user can click through it.
To iterate, edit the file and call canvas_show with the same path again. The Canvas updates in place and keeps a revision.
canvas_show also accepts a file://, http://, or https:// URL. Use it to show a local dev server or a live page.