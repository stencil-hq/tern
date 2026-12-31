/**
 * One entry per control-channel command of `stencil-window`: the inspection
 * commands (`lib/window/src/control.rs`) and the harness scenario commands
 * (`lib/window/src/scenario.rs`), each with a typed parameter schema and the
 * DSL line it sends. The scenario tokenizer treats `#` as a comment and splits
 * on spaces, so every text argument goes through {@link quote}; the inspection
 * commands take their selector verbatim.
 */
import type { CustomToolAPI } from '@oh-my-pi/pi-coding-agent';
import type { ZodLikeSchema } from '@oh-my-pi/omptype/zod';
import { quote } from './control';

type Zod = CustomToolAPI['zod'];

/** Approval tier: `read` observes, `write` drives the app, `exec` reaches app-defined commands. */
export type Tier = 'read' | 'write' | 'exec';

/** Where a reply carries an image: `file`, a `png` path the app wrote; `data`, base64 `data` of an `image/*` `mime`. */
export type ImageReply = 'file' | 'data';

/** Fields every command accepts on top of its own. */
interface Common {
   endpoint?: string | undefined;
   timeoutMs?: number | undefined;
}

/** What a call sends and where. */
export interface Plan {
   line: string;
   endpoint: string | undefined;
   timeoutMs: number | undefined;
}

/** A control command exposed as a tool. */
export interface Command {
   /** Tool name. */
   name: string;
   description: string;
   tier: Tier;
   /** The image the reply carries, which the tool returns beside the text. */
   image: ImageReply | undefined;
   params: ZodLikeSchema<unknown>;
   /** Validates raw tool arguments and renders the command line. */
   plan(raw: unknown): Plan;
}

const MODS = ['ctrl', 'meta', 'alt', 'shift'] as const;
const PHASES = ['none', 'began', 'changed', 'ended', 'canceled', 'maybegin'] as const;
const A11Y_ACTIONS = [
   'click',
   'focus',
   'blur',
   'scroll-into-view',
   'scroll-up',
   'scroll-down',
   'scroll-left',
   'scroll-right',
   'set-scroll-offset',
   'set-value',
   'replace-selected-text',
   'set-text-selection',
   'show-context-menu',
   'expand',
   'collapse',
   'increment',
   'decrement',
] as const;

/** Space-joined `parts` that are present, so optional arguments drop out. */
function words(...parts: (string | number | undefined | false)[]): string {
   return parts.filter(part => part !== undefined && part !== false && part !== '').join(' ');
}

/** `X Y` when both are given, nothing when neither; one alone is an error. */
function optionalPoint(cmd: string, x: number | undefined, y: number | undefined): string {
   if ((x === undefined) !== (y === undefined)) throw new Error(`${cmd}: give both x and y, or neither`);
   return x === undefined ? '' : `${x} ${y}`;
}

/** A click-style target: `X Y`, or a quoted selector for the first matching element. */
function target(
   cmd: string,
   p: { x?: number | undefined; y?: number | undefined; selector?: string | undefined }
): string {
   if (p.selector !== undefined) {
      if (p.x !== undefined || p.y !== undefined) throw new Error(`${cmd}: give x and y, or selector, not both`);
      return quote(p.selector);
   }
   if (p.x === undefined || p.y === undefined) throw new Error(`${cmd}: give x and y, or selector`);
   return `${p.x} ${p.y}`;
}

/** Held modifiers as option words. */
function modifiers(mods: readonly string[] | undefined): string {
   return (mods ?? []).join(' ');
}

/** Builds the command table against the host's zod. */
export function commands(z: Zod): Command[] {
   const common = {
      endpoint: z
         .string()
         .optional()
         .describe(
            'Control endpoint: Unix socket path or loopback TCP port. Default: $STENCIL_GUI_CONTROL, else /tmp/stencil-app.sock (`just serve`). `just live` listens on /tmp/stencil-app-live.sock; tern started with `--control 0` print their port.'
         ),
      timeoutMs: z.number().optional().describe('Give up after this many ms (default 30000).'),
   };
   /** A command's parameter schema: its own fields plus the common ones. */
   const params = <const S extends Record<string, ZodLikeSchema<unknown>>>(shape: S) =>
      z.object({ ...shape, ...common });
   const x = z.number().describe('Viewport x, CSS px');
   const y = z.number().describe('Viewport y, CSS px');
   const optX = z.number().optional().describe('Viewport x, CSS px');
   const optY = z.number().optional().describe('Viewport y, CSS px');
   const selector = z.string().describe('CSS selector (first match wins)');
   const mods = z.array(z.enum(MODS)).optional().describe('Modifiers held during the input');
   const steps = z.number().optional().describe('Interpolated 120 Hz frames (default: command default)');

   /** Defines a command from its schema and line builder. */
   const def = <T extends Common>(spec: {
      name: string;
      description: string;
      tier: Tier;
      image?: ImageReply;
      params: ZodLikeSchema<T>;
      line: (p: T) => string;
   }): Command => ({
      name: `gui_${spec.name.replaceAll('-', '_')}`,
      description: spec.description,
      tier: spec.tier,
      image: spec.image,
      params: spec.params,
      plan(raw) {
         const p = spec.params.parse(raw);
         return { line: spec.line(p), endpoint: p.endpoint, timeoutMs: p.timeoutMs };
      },
   });
   /** A command that takes no arguments of its own: its word is its name. */
   const bare = (name: string, tier: Tier, description: string) =>
      def({ name, description, tier, params: params({}), line: () => name });

   return [
      // Inspection commands (control.rs).
      def({
         name: 'dump',
         tier: 'read',
         description:
            'Layout dump of the live document (the JSON written next to shots): every element with its path, box and computed geometry. Optional CSS selector narrows it. Sends `dump [selector]`.',
         params: params({ selector: z.string().optional().describe('CSS selector to restrict the dump to') }),
         line: p => words('dump', p.selector),
      }),
      def({
         name: 'tree',
         tier: 'read',
         description:
            'Visible element tree, or with a selector the visible matches with their text, values and focus. Sends `tree [selector]`.',
         params: params({ selector: z.string().optional().describe('CSS selector; omit for the whole tree') }),
         line: p => words('tree', p.selector),
      }),
      def({
         name: 'pick',
         tier: 'read',
         description: 'The element at a viewport point (path, box, styles that matter). Sends `pick x y`.',
         params: params({ x, y }),
         line: p => `pick ${p.x} ${p.y}`,
      }),
      bare('state', 'read', "The app's own state JSON (`App::state`): tabs, selection, settings, whatever it exposes."),
      bare(
         'stats',
         'read',
         'Clocks, frames, document size, viewport and scale, pointer, resolved cursor, what keeps frames coming (animations, caret, next timer), any drag out of the window and the renderer GPU memory (`gpu`: bytes by kind, the largest fragment canvases by element).'
      ),
      bare('layers', 'read', "The last frame's compositing layers in paint order: depth, bounds, opacity, clip, mask, filters."),
      bare(
         'a11y',
         'read',
         'The accessibility tree as assistive technology sees it (roles, names, states, bounds, supported actions). Use gui_a11y_action to perform an action.'
      ),
      bare(
         'menus',
         'read',
         "The document's native menus: menu bar, Dock menu, tray and any open context menu as rows (id, label, enabled, checked, accelerator, submenu items)."
      ),
      bare(
         'system',
         'read',
         'System integration state: pending dialogs (ids), notifications, push (whether the app registered, and the grants it set keys for), badge, progress, title, recent documents, global shortcuts, secure input, accent, displays and a log of one-shot requests (dialogs, shell calls, clipboard writes).'
      ),
      def({
         name: 'css',
         tier: 'write',
         description:
            "Restyle the running app without a rebuild. `reload`: read every sheet's file again (the workspace's CSS files, found from the app cwd up, and files loaded with `path`) and swap in those that changed, in place; edit the real CSS file, then reload. No arguments: list sheets in cascade order with rule counts and files. `name` alone: drop that sheet. `name` + `path`: replace sheet `name` with the CSS file (read relative to the app cwd; no whitespace in name/path) in its place in the cascade (a built-in name re-styles it); a new `name` goes after every sheet, so the patch overrides equal-specificity rules. Parse errors are reported and dropped.",
         params: params({
            reload: z.boolean().optional().describe('Reload every sheet whose file changed'),
            name: z.string().optional().describe('Sheet name'),
            path: z.string().optional().describe('CSS file to load'),
         }),
         line(p) {
            if (p.reload) {
               if (p.name !== undefined || p.path !== undefined) throw new Error('css: reload takes no name or path');
               return 'css reload';
            }
            if (p.path !== undefined && p.name === undefined) throw new Error('css: path needs a sheet name');
            for (const part of [p.name, p.path]) {
               if (part !== undefined && /\s/.test(part)) throw new Error(`css: no whitespace allowed in ${JSON.stringify(part)}`);
            }
            return words('css', p.name, p.path);
         },
      }),
      def({
         name: 'perf',
         tier: 'write',
         description:
            'Frame timing. No mode: summary since the last reset (p50/p95/max per phase). `on` starts a fresh collection (GPU timestamps when available), `off` stops it (headless), `reset` restarts it.',
         params: params({ mode: z.enum(['on', 'off', 'reset']).optional() }),
         line: p => words('perf', p.mode),
      }),
      def({
         name: 'trace',
         tier: 'write',
         description:
            "Profile the app as a Chrome trace (open the file in ui.perfetto.dev). `start` records the process's spans and events (default every stencil_* span; `directives` like `stencil_ui=trace,warn` choose), `stop` finishes the file and returns its path, entry count and size; no mode: the file being recorded, if any.",
         params: params({
            mode: z.enum(['start', 'stop']).optional(),
            directives: z.string().optional().describe('Filter directives for `start`: target=level pairs, comma-separated, no spaces'),
         }),
         line(p) {
            if (p.directives !== undefined && p.mode !== 'start') throw new Error('trace: directives need mode start');
            if (p.directives !== undefined && /\s/.test(p.directives)) throw new Error('trace: no whitespace allowed in directives');
            return words('trace', p.mode, p.directives);
         },
      }),
      def({
         name: 'resize',
         tier: 'write',
         description: 'Resize the viewport (headless) or window content (live) without a settle. Sends `resize W H`.',
         params: params({ w: z.number().positive().describe('Width, CSS px'), h: z.number().positive().describe('Height, CSS px') }),
         line: p => `resize ${p.w} ${p.h}`,
      }),
      bare('thaw', 'write', 'Undo gui_freeze_anims: resume the document timeline.'),
      bare('quit', 'write', 'Stop the headless server or close the app.'),

      // Scenario commands (scenario.rs): viewport and time.
      def({
         name: 'size',
         tier: 'write',
         description: 'Set the viewport in CSS px and optionally the device scale (headless renderer).',
         params: params({
            w: z.number().positive().describe('Width, CSS px'),
            h: z.number().positive().describe('Height, CSS px'),
            scale: z.number().positive().optional().describe('Device px per CSS px; omitted keeps the current one'),
         }),
         line: p => words('size', p.w, p.h, p.scale),
      }),
      def({
         name: 'wait',
         tier: 'write',
         description: 'Let app time pass (frames at 120 Hz). Raise timeoutMs for long waits.',
         params: params({ ms: z.number().nonnegative().describe('Milliseconds') }),
         line: p => `wait ${p.ms}`,
      }),

      // Pointer.
      def({
         name: 'move',
         tier: 'write',
         description: 'Move the pointer to a viewport point.',
         params: params({ x, y }),
         line: p => `move ${p.x} ${p.y}`,
      }),
      def({
         name: 'down',
         tier: 'write',
         description: 'Primary button press, first moving to x,y when given. With gui_move and gui_up it draws drags.',
         params: params({ x: optX, y: optY }),
         line: p => words('down', optionalPoint('down', p.x, p.y)),
      }),
      def({
         name: 'up',
         tier: 'write',
         description: 'Primary button release, first moving to x,y when given.',
         params: params({ x: optX, y: optY }),
         line: p => words('up', optionalPoint('up', p.x, p.y)),
      }),
      ...(['click', 'dblclick'] as const).map(name =>
         def({
            name,
            tier: 'write',
            description: `${name === 'click' ? 'Click' : 'Double-click (second click has click count 2)'} at a viewport point or the center of the first element matching a selector, optionally with the secondary button and held modifiers.`,
            params: params({
               x: optX,
               y: optY,
               selector: z.string().optional().describe('CSS selector; alternative to x,y'),
               right: z.boolean().optional().describe('Secondary button'),
               mods,
            }),
            line: p => words(name, target(name, p), p.right === true && 'right', modifiers(p.mods)),
         })
      ),
      def({
         name: 'hover',
         tier: 'write',
         description:
            "Move the pointer to an element's center. Its tooltip shows once the pointer rests 500 ms: hover, then gui_wait 700.",
         params: params({ selector }),
         line: p => `hover ${quote(p.selector)}`,
      }),
      def({
         name: 'wheel',
         tier: 'write',
         description: 'Wheel/trackpad scroll at the current pointer position.',
         params: params({
            dx: z.number().describe('Horizontal delta, CSS px (or lines with `lines`)'),
            dy: z.number().describe('Vertical delta, CSS px (or lines with `lines`)'),
            mods,
            phase: z.enum(PHASES).optional().describe('Trackpad scroll phase'),
            momentum: z.enum(PHASES).optional().describe('Trackpad momentum phase'),
            lines: z.boolean().optional().describe('Deltas are lines, not pixels'),
         }),
         line: p =>
            words(
               'wheel',
               p.dx,
               p.dy,
               modifiers(p.mods),
               p.phase && `phase ${p.phase}`,
               p.momentum && `momentum ${p.momentum}`,
               p.lines === true && 'lines'
            ),
      }),
      def({
         name: 'pinch',
         tier: 'write',
         description: 'Phased trackpad pinch anchored at x,y: Began, `steps` Changed magnifications multiplying to `scale`, Ended.',
         params: params({ x, y, scale: z.number().positive().describe('Total zoom factor (2 zooms in 2x)'), steps }),
         line: p => words('pinch', p.x, p.y, p.scale, p.steps !== undefined && `steps ${p.steps}`),
      }),
      def({
         name: 'rotate',
         tier: 'write',
         description: 'Phased trackpad rotation about x,y by `degrees` (positive clockwise).',
         params: params({ x, y, degrees: z.number().describe('Total rotation, degrees'), steps }),
         line: p => words('rotate', p.x, p.y, p.degrees, p.steps !== undefined && `steps ${p.steps}`),
      }),
      def({
         name: 'smart-magnify',
         tier: 'write',
         description: 'Two-finger double tap at x,y.',
         params: params({ x, y }),
         line: p => `smart-magnify ${p.x} ${p.y}`,
      }),
      def({
         name: 'swipe',
         tier: 'write',
         description:
            'Trackpad swipe. left/right: a two-finger scroll gesture (the document may turn it into a navigation swipe); `discrete` sends one three-finger swipe instead, `fingers` three fingers moving together as up/down do. up/down: three fingers moving together until swipe progress `to` (0-1, default 1); `hold` leaves them down for a shot of the held gesture. At x,y or the current pointer.',
         params: params({
            direction: z.enum(['left', 'right', 'up', 'down']),
            x: optX,
            y: optY,
            discrete: z.boolean().optional(),
            fingers: z.boolean().optional().describe('left/right: three fingers moving together'),
            to: z.number().positive().max(1).optional().describe('up/down or fingers: target progress in (0, 1]'),
            hold: z.boolean().optional().describe('up/down or fingers: keep fingers down'),
         }),
         line: p =>
            words(
               'swipe',
               p.direction,
               optionalPoint('swipe', p.x, p.y),
               p.discrete === true && 'discrete',
               p.fingers === true && 'fingers',
               p.to !== undefined && `to ${p.to}`,
               p.hold === true && 'hold'
            ),
      }),
      def({
         name: 'force-click',
         tier: 'write',
         description: 'Force Touch click at a point or selector: press, pressure stage 1, stage 2, stage 1, release.',
         params: params({ x: optX, y: optY, selector: z.string().optional().describe('CSS selector; alternative to x,y') }),
         line: p => `force-click ${target('force-click', p)}`,
      }),
      def({
         name: 'touch',
         tier: 'write',
         description:
            'A finger on a touch screen (the first finger down is the primary pointer). down/up/move need x,y; move may set `steps`; cancel takes only the id. A long press is touch down, gui_wait 600, touch up.',
         params: params({
            action: z.enum(['down', 'move', 'up', 'cancel']),
            id: z.number().int().nonnegative().describe('Touch pointer id'),
            x: optX,
            y: optY,
            steps,
         }),
         line(p) {
            if (p.action === 'cancel') return `touch cancel ${p.id}`;
            if (p.x === undefined || p.y === undefined) throw new Error(`touch ${p.action}: needs x and y`);
            return words('touch', p.action, p.id, p.x, p.y, p.action === 'move' && p.steps !== undefined && `steps ${p.steps}`);
         },
      }),

      // Keyboard and IME.
      def({
         name: 'key',
         tier: 'write',
         description: 'Press and release a key combo, e.g. `Meta+k`, `Escape`, `Shift+Tab`, `[`. `Meta` is the platform shortcut key (⌘ on macOS, Ctrl on Windows and Linux); `Ctrl` is ⌃ on macOS but the Windows/Super key elsewhere, so a terminal program\'s Ctrl+D on Windows is `Meta+d`.',
         params: params({ combo: z.string() }),
         line: p => `key ${quote(p.combo)}`,
      }),
      def({
         name: 'keydown',
         tier: 'write',
         description: 'Key down only.',
         params: params({ combo: z.string() }),
         line: p => `keydown ${quote(p.combo)}`,
      }),
      def({
         name: 'keyup',
         tier: 'write',
         description: 'Key up only.',
         params: params({ combo: z.string() }),
         line: p => `keyup ${quote(p.combo)}`,
      }),
      def({
         name: 'type',
         tier: 'write',
         description: 'Type text into the focused element.',
         params: params({ text: z.string() }),
         line: p => `type ${quote(p.text)}`,
      }),
      def({
         name: 'preedit',
         tier: 'write',
         description: 'IME composition text (empty ends the composition).',
         params: params({ text: z.string() }),
         line: p => `preedit ${quote(p.text)}`,
      }),
      def({
         name: 'commit',
         tier: 'write',
         description:
            'IME-committed text. With `key`, the IME commits as that key goes down and passes the key on (macOS Hangul input methods on Enter, Tab, Escape, arrows).',
         params: params({
            text: z.string(),
            key: z.string().optional().describe('Combo the IME commits on and passes on, e.g. `Enter`'),
         }),
         line: p => words('commit', quote(p.text), p.key !== undefined && quote(p.key)),
      }),

      // Window, appearance, time.
      def({
         name: 'window-focus',
         tier: 'write',
         description: 'The window becomes (on) or stops being (off) the key window.',
         params: params({ on: z.boolean() }),
         line: p => `window-focus ${p.on ? 'on' : 'off'}`,
      }),
      def({
         name: 'appearance',
         tier: 'write',
         description: 'Set the system appearance every document follows.',
         params: params({ mode: z.enum(['light', 'dark']) }),
         line: p => `appearance ${p.mode}`,
      }),
      bare('freeze-anims', 'write', 'Stop the document timeline (no timers fire). Undo with gui_thaw.'),
      def({
         name: 'motion-at',
         tier: 'write',
         description:
            'Stop the timeline and put every running animation (CSS, WAAPI, screen effect) `ms` into its run, so the next shot shows that frame. Put gui_freeze_anims before the trigger when a timer would otherwise finish the motion.',
         params: params({ ms: z.number().nonnegative() }),
         line: p => `motion-at ${p.ms}`,
      }),

      // Capture and routing.
      def({
         name: 'shot',
         tier: 'write',
         image: 'file',
         description:
            'Capture the current frame to <out>/<name>.png plus <name>.layout.json (out is the app\'s --out; live: target/shots/<app>/live). Returns the paths and the image itself.',
         params: params({ name: z.string().describe('Shot name (file stem)') }),
         line: p => `shot ${quote(p.name)}`,
      }),
      def({
         name: 'record',
         tier: 'write',
         description:
            "Film the target document into a video (headless `serve` only; needs ffmpeg). `start` begins <out>/<name>.mp4 and replies its path: from then on a frame every speed×1000/fps ms of app time (speed 1 real time, 20 a time-lapse, 0.25 slow motion), through waits, typing and gestures alike; quiet time between your calls is left out. `speed` changes the pace mid-recording; `stop` finishes the file (frames, encoded: those that changed, seconds, size). View the result with `read <path>`.",
         params: params({
            action: z.enum(['start', 'speed', 'stop']),
            name: z.string().optional().describe('Video file stem, [A-Za-z0-9_.-]+ (start)'),
            fps: z.number().int().min(1).max(240).optional().describe('Frames per second of video (start; default 60)'),
            speed: z.number().positive().optional().describe('App time per video time (start, speed; default 1)'),
         }),
         line(p) {
            if (p.action === 'stop') return 'record stop';
            if (p.action === 'speed') {
               if (p.speed === undefined) throw new Error('record speed: give speed');
               return `record speed ${p.speed}`;
            }
            if (p.name === undefined) throw new Error('record start: give name');
            return words('record start', quote(p.name), p.fps !== undefined && `fps ${p.fps}`, p.speed !== undefined && `speed ${p.speed}`);
         },
      }),
      def({
         name: 'target',
         tier: 'write',
         description: "Send later input and inspection commands to another of the app's documents (Reel: `popup`); `main` is the first.",
         params: params({ name: z.string() }),
         line: p => `target ${quote(p.name)}`,
      }),
      def({
         name: 'menu',
         tier: 'write',
         description: 'Choose an enabled menu action (id from gui_menus) of the target document; closes an open context menu.',
         params: params({ id: z.string() }),
         line: p => `menu ${quote(p.id)}`,
      }),
      bare('menu-close', 'write', "Dismiss the target document's open context menu."),

      // Assistive technology.
      def({
         name: 'a11y-action',
         tier: 'write',
         description:
            'An assistive-technology action on the first element matching `selector`, as a screen reader requests it. `value` is required for set-value / replace-selected-text (text), set-scroll-offset ("X,Y") and set-text-selection ("ANCHOR,FOCUS"), and forbidden otherwise.',
         params: params({
            action: z.enum(A11Y_ACTIONS),
            selector,
            value: z.string().optional(),
         }),
         line: p => words('a11y', p.action, quote(p.selector), p.value !== undefined && quote(p.value)),
      }),

      // Drag and drop.
      def({
         name: 'drop',
         tier: 'write',
         description:
            'A system drag from another app carrying files, text and/or URLs enters the window at the target, moves over it and drops. `op` limits the source to one operation (default: any). Fails when the target rejects the drag.',
         params: params({
            x: optX,
            y: optY,
            selector: z.string().optional().describe('CSS selector; alternative to x,y'),
            files: z.array(z.string()).optional(),
            text: z.string().optional(),
            urls: z.array(z.string()).optional(),
            op: z.enum(['copy', 'move', 'link']).optional(),
         }),
         line: p =>
            words(
               'drop',
               target('drop', p),
               ...(p.files ?? []).map(file => `file ${quote(file)}`),
               p.text !== undefined && `text ${quote(p.text)}`,
               ...(p.urls ?? []).map(url => `url ${quote(url)}`),
               p.op
            ),
      }),
      def({
         name: 'drag-end',
         tier: 'write',
         description: 'The system ends the target document\'s drag out of the window with the given operation (default none: canceled). Fails when no drag is in progress.',
         params: params({ op: z.enum(['copy', 'move', 'link', 'none']).optional() }),
         line: p => `drag-end ${p.op ?? 'none'}`,
      }),

      // Web views.
      def({
         name: 'webview',
         tier: 'write',
         description:
            'What the web view of the first element matching `selector` that has one reports, as its page would (gui_stats lists web views): `title`, `url`, `failed`, `new-window`, `inspector-page` (its Web Inspector served at a URL) or `inspector-unavailable` (a message for the user) with `text`, `loading` with `progress` 0–1 (1: done), `history` with `back`/`forward`, `focus` with `focused`, `security-key` (a refused WebAuthn request). Fails when no match has a web view.',
         params: params({
            selector,
            report: z.enum([
               'title',
               'url',
               'loading',
               'failed',
               'history',
               'focus',
               'new-window',
               'inspector-page',
               'inspector-unavailable',
               'security-key',
            ]),
            text: z.string().optional(),
            progress: z.number().min(0).max(1).optional(),
            back: z.boolean().optional(),
            forward: z.boolean().optional(),
            focused: z.boolean().optional(),
         }),
         line(p) {
            const head = words('webview', quote(p.selector), p.report);
            switch (p.report) {
               case 'loading':
                  return words(head, p.progress ?? 1);
               case 'history':
                  return words(head, String(p.back ?? false), String(p.forward ?? false));
               case 'focus':
                  return words(head, p.focused === false ? 'off' : 'on');
               case 'security-key':
                  return head;
               default:
                  return words(head, quote(p.text ?? ''));
            }
         },
      }),
      def({
         name: 'webcall',
         tier: 'exec',
         image: 'data',
         description:
            "Run a web call on the native page of the first element matching `selector` that shows one (gui_tree marks those `web`). Live windows (`<app> --control EP`) only: headless sessions show no pages. gui_shot never contains a native page; `capture` returns its pixels as an image (`args`: `rect` {x, y, width, height}, `full`, `scale`, `format` png|jpeg, `quality`). `eval` runs `args.function` (a function expression's source; `args`, `world` page|isolated, `frame`) and answers `value`. `pdf` answers base64 `data`; `input` sends trusted `args.events`. Every op's fields: lib/webview/src/call.rs.",
         params: params({
            selector: z.string().describe('CSS selector of an element showing a page (PDF/video/audio file blocks, browser blocks)'),
            op: z.enum([
               'eval',
               'capture',
               'pdf',
               'input',
               'edit',
               'cookies',
               'setCookie',
               'deleteCookie',
               'scripts',
               'agent',
               'media',
               'appearance',
               'dialogs',
               'dialog',
               'files',
               'downloads',
               'allow',
               'credentials',
               'insecure',
            ]),
            args: z
               .record(z.string(), z.unknown())
               .optional()
               .describe('The op\'s other fields, e.g. eval {"function": "() => document.title"}, capture {"full": true}'),
         }),
         // The app reads the selector verbatim up to the JSON's `{`. Spaces escaped inside JSON strings keep
         // the line tokenizer, which runs first, from opening a quoted token at a string's closing quote.
         line: p => `webcall ${p.selector} ${JSON.stringify({ ...p.args, op: p.op }).replaceAll(' ', '\\u0020')}`,
      }),

      // System integration.
      def({
         name: 'dialog',
         tier: 'write',
         description:
            'Answer a pending dialog (headless only; the oldest one, or `id` from gui_system): `open` with `paths`, `save` with one path, `cancel`, or `button` `index` (from 0) with optional `checked`. Fails when none is pending or the answer does not fit.',
         params: params({
            id: z.number().int().nonnegative().optional().describe('Dialog id; default: the oldest pending'),
            answer: z.enum(['open', 'save', 'cancel', 'button']),
            paths: z.array(z.string()).optional().describe('open: files; save: exactly one'),
            index: z.number().int().nonnegative().optional().describe('button: index from 0'),
            checked: z.boolean().optional().describe('button: set the message box checkbox'),
         }),
         line(p) {
            const head = words('dialog', p.id);
            switch (p.answer) {
               case 'open':
                  if (!p.paths?.length) throw new Error('dialog open: needs paths');
                  return words(head, 'open', ...p.paths.map(quote));
               case 'save':
                  if (p.paths?.length !== 1) throw new Error('dialog save: needs exactly one path');
                  return words(head, 'save', quote(p.paths[0] ?? ''));
               case 'cancel':
                  return words(head, 'cancel');
               case 'button':
                  if (p.index === undefined) throw new Error('dialog button: needs index');
                  return words(head, 'button', p.index, p.checked === undefined ? undefined : p.checked ? 'checked' : 'unchecked');
            }
         },
      }),
      def({
         name: 'notification-click',
         tier: 'write',
         description: 'Click a posted notification (id from gui_system) or one of its action buttons.',
         params: params({ id: z.string(), action: z.string().optional() }),
         line: p => words('notification-click', quote(p.id), p.action !== undefined && quote(p.action)),
      }),
      def({
         name: 'global-shortcut',
         tier: 'write',
         description: 'Press a registered global shortcut, e.g. `CmdOrCtrl+Shift+K`. Fails when not registered.',
         params: params({ accelerator: z.string() }),
         line: p => `global-shortcut ${quote(p.accelerator)}`,
      }),
      def({
         name: 'open-files',
         tier: 'write',
         description: 'The system asks the app to open files.',
         params: params({ paths: z.array(z.string()).min(1) }),
         line: p => words('open-files', ...p.paths.map(quote)),
      }),
      def({
         name: 'open-url',
         tier: 'write',
         description: 'The system asks the app to open a URL.',
         params: params({ url: z.string() }),
         line: p => `open-url ${quote(p.url)}`,
      }),
      def({
         name: 'second-instance',
         tier: 'write',
         description: 'A second launch hands its arguments to the running instance.',
         params: params({ args: z.array(z.string()).optional() }),
         line: p => words('second-instance', ...(p.args ?? []).map(quote)),
      }),
      def({
         name: 'power',
         tier: 'write',
         description: 'A power or session change, or the system running short of memory.',
         params: params({
            event: z.enum(['suspend', 'resume', 'display-wake', 'lock', 'unlock', 'low-memory']),
         }),
         line: p => `power ${p.event}`,
      }),
      def({
         name: 'app-phase',
         tier: 'write',
         description: 'A phone app becomes active, is interrupted or leaves the screen.',
         params: params({ phase: z.enum(['active', 'inactive', 'background']) }),
         line: p => `app-phase ${p.phase}`,
      }),
      def({
         name: 'push-token',
         tier: 'write',
         description:
            "The push service answers the app's push registration with a device `token`, or refuses it with `fail` (the reason). Sent again with another token, the system replaced it. Headless: fails until the app registered (gui_system shows push.registering).",
         params: params({ token: z.string().optional(), fail: z.string().optional() }),
         line: p => (p.fail === undefined ? `push-token ${quote(p.token ?? '')}` : `push-token fail ${quote(p.fail)}`),
      }),
      def({
         name: 'live-activity-token',
         tier: 'write',
         description:
            "The system gives the app the push token of its live activity `id` (omit `id`: the token that starts one by push). Omit `token` to take that token away. gui_system lists the shown activities under liveActivities.shown.",
         params: params({ id: z.string().optional(), token: z.string().optional() }),
         line: p =>
            words(
               'live-activity-token',
               p.id === undefined ? undefined : quote(p.id),
               p.token === undefined ? 'none' : quote(p.token),
            ),
      }),
      def({
         name: 'live-activity-answer',
         tier: 'write',
         description:
            'Press a button on live activity `id`: `answer` (allow-once, allow-session, deny) to the question `ask`. The activity need not be shown: the system delivers it to an app it launched for it too.',
         params: params({ id: z.string(), ask: z.string(), answer: z.string() }),
         line: p => `live-activity-answer ${quote(p.id)} ${quote(p.ask)} ${quote(p.answer)}`,
      }),
      def({
         name: 'share-finish',
         tier: 'write',
         description: 'The shown share UI closes, having shared through `service` (default: canceled). Headless only; fails when none is shown.',
         params: params({ service: z.string().optional() }),
         line: p => `share-finish ${p.service === undefined ? 'cancel' : quote(p.service)}`,
      }),
      def({
         name: 'spelling',
         tier: 'write',
         description:
            "Spell-check the target document's text fields against a deterministic dictionary in which exactly `words` are misspelled (`WORD=GUESS,GUESS` sets the menu's suggestions). No arguments marks nothing; `off` turns spell checking off.",
         params: params({ words: z.array(z.string()).optional(), off: z.boolean().optional() }),
         line(p) {
            if (p.off === true) {
               if (p.words?.length) throw new Error('spelling: off takes no words');
               return 'spelling off';
            }
            return words('spelling', ...(p.words ?? []).map(quote));
         },
      }),

      // App-defined (world) commands.
      def({
         name: 'ctl',
         tier: 'exec',
         description:
            'Send one raw command line, for the running app\'s own scenario commands that have no dedicated tool. stencil-app: theme, reset, stage, run, ff, hold, focus, open, close, bar, sidebar, review, camera, fit. tern: ready, run "<cmd>" (types into a shell), split, tab, palette, find, layout, alert, inbox, prefs, … (`tern` crate docs). Quote text arguments with double quotes; `#` starts a comment.',
         params: params({ command: z.string().describe('The command line, e.g. `view graph`') }),
         line: p => p.command,
      }),
   ];
}
