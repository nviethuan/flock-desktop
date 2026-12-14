import { useEffect, useState } from 'react';
import type {
  CSSProperties,
  FocusEvent as ReactFocusEvent,
  PointerEvent as ReactPointerEvent,
} from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useTodos } from '../hooks/useTodos';
import { useSettings } from '../hooks/useSettings';
import { digitalTextStyle, resolveDigitalColor } from '../lib/colors';
import { beginWindowDrag } from '../lib/drag';
import { fontStack } from '../lib/fonts';
import { settingsReady } from '../lib/settings';
import {
  acknowledgeTodoWidgetAttention,
  formatRemaining,
  nextOccurrenceMs,
  refreshTodos,
  remainingMs,
  repeatDays,
  todoProgress,
  unpinTodoWidget,
  withRepeatTiming,
  workTimeRemainingMs,
} from '../lib/todos';
import type { Todo } from '../lib/todos';

function momentLabel(at: number): string {
  return new Date(at).toLocaleString(undefined, {
    weekday: 'short',
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
  });
}

function dueLabel(todo: Todo): string {
  if (!todo.dueAt) return 'No deadline set';
  const due = Date.parse(todo.dueAt);
  if (!Number.isFinite(due)) return 'No deadline set';
  return momentLabel(due);
}

/** Window label `todo-<id>` names the todo this window shows. */
const todoId = (() => {
  try {
    const label = getCurrentWindow().label;
    return label.startsWith('todo-') ? label.slice(5) : '';
  } catch {
    return '';
  }
})();

/**
 * One todo widget: a transparent, always-on-top window that shows a single todo and a
 * live countdown to its deadline. Several can be open at once, one per todo. It is
 * display-only — CRUD lives in Settings — but the card can be dragged and double-clicked
 * to open the panel.
 */
export default function TodoWidget() {
  const snapshot = useTodos();
  // A widget with no opacity of its own follows the tray's app-wide value, like a clock.
  const settings = useSettings();
  const [now, setNow] = useState(() => Date.now());
  const widget = snapshot.config.widgets.find((entry) => entry.todoId === todoId) ?? null;

  // The close button is chrome, not content: it shows for the first three seconds, then
  // only while the pointer is over the widget or keyboard focus is inside it.
  const [controlsVisible, setControlsVisible] = useState(true);
  const [hovered, setHovered] = useState(false);
  const [focusWithin, setFocusWithin] = useState(false);
  const [windowFocused, setWindowFocused] = useState(false);

  // The tray's app-wide opacity arrives with the settings snapshot, so this window has to
  // join that stream; a failed read only leaves the widget at its default opacity.
  useEffect(() => {
    void settingsReady().catch(() => {
      /* the widget keeps the default opacity if settings cannot be read */
    });
  }, []);

  useEffect(() => {
    const timer = window.setTimeout(() => setControlsVisible(false), 3000);
    return () => window.clearTimeout(timer);
  }, []);

  // `focus` also means the widget window itself: clicking the card reveals the control
  // again, and it hides once the user focuses something else.
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    try {
      void getCurrentWindow()
        .onFocusChanged(({ payload }) => {
          if (!disposed) setWindowFocused(payload);
        })
        .then((unlistenFn) => {
          if (disposed) unlistenFn();
          else unlisten = unlistenFn;
        })
        .catch(() => {
          /* focus tracking is a nicety; hover and focus-within still work */
        });
    } catch {
      /* a plain browser session has no Tauri window */
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const revealControls = controlsVisible || hovered || focusWithin || windowFocused;
  const unpinClass = revealControls
    ? 'todo-widget__unpin'
    : 'todo-widget__unpin todo-widget__unpin--hidden';
  const revealProps = {
    onPointerEnter: () => {
      setHovered(true);
      // Hovering ends the arrival animation for good, not just while the pointer is here.
      if (widget?.attentionPending) {
        void acknowledgeTodoWidgetAttention(todoId).catch(() => {
          /* the local hover state already stopped the animation */
        });
      }
    },
    onPointerLeave: () => setHovered(false),
    onFocus: () => setFocusWithin(true),
    onBlur: (event: ReactFocusEvent<HTMLDivElement>) => {
      const next = event.relatedTarget;
      if (!(next instanceof Node) || !event.currentTarget.contains(next)) setFocusWithin(false);
    },
  };

  // Pull the latest list once when the widget opens; failures keep the cached list.
  useEffect(() => {
    void refreshTodos().catch(() => {
      /* offline or not configured: the cache and the Settings panel explain it */
    });
  }, []);

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);

  if (!widget) return null;

  const todo = snapshot.todos.find((entry) => entry.id === widget.todoId) ?? null;
  const days = repeatDays(snapshot.config, widget.todoId);
  const accent = resolveDigitalColor(widget.color);

  const openSettings = (): void => {
    void invoke('show_settings').catch(() => {
      /* the tray still opens the panel if this fails */
    });
  };

  const beginDrag = (event: ReactPointerEvent<HTMLDivElement>): void => {
    if (event.button !== 0) return;
    if (event.detail >= 2) {
      openSettings();
      return;
    }
    beginWindowDrag(event.nativeEvent);
  };

  const unpin = (event: ReactPointerEvent<HTMLButtonElement>): void => {
    event.stopPropagation();
    void unpinTodoWidget(todoId).catch(() => {
      /* the widget closes when Rust removes it; a failure must not trap the pointer */
    });
  };

  // `zoom` scales the whole card to the window size set by the Settings slider.
  // A widget that just opened at its start time nudges until the first hover.
  const attentionClass =
    widget.attentionPending && widget.attention !== 'none' && !hovered
      ? ` todo-widget--attention animate__animated animate__${widget.attention}`
      : '';

  const opacity = widget.opacity || settings?.opacity || 100;
  const cardStyle = {
    '--todo-accent': accent,
    zoom: widget.scale,
    opacity: opacity / 100,
  } as CSSProperties;


  if (!todo) {
    return (
      <div
        className={`todo-widget${attentionClass}`}
        style={cardStyle}
        onPointerDown={beginDrag}
        onDoubleClick={openSettings}
        {...revealProps}
      >
        <div className={widget.backdrop ? 'todo-widget__card todo-widget__card--backdrop' : 'todo-widget__card'}>
          <header className="todo-widget__header">
            <span className="todo-widget__eyebrow">TODO</span>
            <button
              type="button"
              className={unpinClass}
              aria-label="Remove the todo widget"
              onPointerDown={(event) => event.stopPropagation()}
              onClick={unpin}
            >
              ×
            </button>
          </header>
          <p className="todo-widget__title">This todo is no longer in the list</p>
          <div className="todo-widget__countdown todo-widget__countdown--empty">—</div>
          <footer className="todo-widget__footer">
            Refresh it in Settings → Todos, or unpin this widget.
          </footer>
        </div>
      </div>
    );
  }

  // A loop counts down to its current occurrence, not to the first one that already passed.
  const shown = withRepeatTiming(todo, days, now);
  // Work time counts only the working hours between now and the deadline; off counts them all.
  const dueMs = shown.dueAt ? Date.parse(shown.dueAt) : NaN;
  const remaining =
    (Number.isFinite(dueMs)
      ? workTimeRemainingMs(now, dueMs, snapshot.config.workTime)
      : null) ?? remainingMs(shown, now);
  // A loop's tick only finishes the occurrence on screen (Rust reopens the widget on the next
  // selected day), so a loop counts down again instead of staying DONE.
  const done = todo.isCompleted && days.length === 0;
  // An `at` loop has no duration to run down: its deadline *is* the moment it fires, so it
  // opened on "+00:00:00 · Overdue" and stayed there, which read as a bug. With nothing left
  // to count down, it counts down to the next occurrence instead. A loop with a duration (or
  // a todo that runs once) keeps counting up past its deadline, where that is the point.
  const next =
    days.length > 0 && !todo.durationSeconds ? nextOccurrenceMs(shown, days, now) : null;
  // The wall clock decides Overdue, not the sign: Work time can leave no working hour between
  // the deadline and now, and that is still overdue.
  const overdue =
    !done && next === null && Number.isFinite(dueMs) && dueMs <= now;
  // The bar follows the same clock as the number: Work time makes both count working hours.
  const progress =
    done || next !== null ? null : todoProgress(shown, now, snapshot.config.workTime);

  const countdown = done
    ? 'DONE'
    : next !== null
      ? formatRemaining(next - now)
      : remaining === null
        ? '—'
        : overdue
          ? `+${formatRemaining(remaining)}`
          : formatRemaining(remaining);

  const footer = done
    ? `Completed · ${dueLabel(shown)}`
    : next !== null
      ? `Next ${momentLabel(next)}`
      : overdue
        ? `Was due ${dueLabel(shown)}`
        : dueLabel(shown);

  return (
    <div
      className={`todo-widget${attentionClass}`}
      style={cardStyle}
      onPointerDown={beginDrag}
      onDoubleClick={openSettings}
      {...revealProps}
    >
      <div className={widget.backdrop ? 'todo-widget__card todo-widget__card--backdrop' : 'todo-widget__card'}>
        <header className="todo-widget__header">
          <span className="todo-widget__eyebrow">TODO</span>
          {done ? (
            <span className="todo-widget__badge todo-widget__badge--done">Completed</span>
          ) : overdue ? (
            <span className="todo-widget__badge todo-widget__badge--late">Overdue</span>
          ) : null}
          <button
            type="button"
            className={unpinClass}
            aria-label="Remove the todo widget"
            title="Remove the todo widget"
            onPointerDown={(event) => event.stopPropagation()}
            onClick={unpin}
          >
            ×
          </button>
        </header>

        <p
          className={done ? 'todo-widget__title todo-widget__title--done' : 'todo-widget__title'}
          title={todo.title}
        >
          {todo.title}
        </p>

        <div
          className={
            done
              ? 'todo-widget__countdown todo-widget__countdown--done'
              : overdue
                ? 'todo-widget__countdown todo-widget__countdown--late'
                : 'todo-widget__countdown'
          }
          style={{
            fontFamily: fontStack('jetbrains-mono'),
            ...(done || overdue ? {} : digitalTextStyle(widget.color, widget.neon)),
          }}
        >
          {countdown}
        </div>

        {progress !== null ? (
          <div className="todo-widget__progress" aria-hidden="true">
            <span style={{ width: `${progress}%` }} />
          </div>
        ) : null}

        <footer className="todo-widget__footer">{footer}</footer>
      </div>
    </div>
  );
}
