import { useEffect, useState } from 'react';
import { useTodos } from '../hooks/useTodos';
import { useSettings } from '../hooks/useSettings';
import { DIGITAL_COLORS, digitalColorLabel } from '../lib/colors';
import {
  createTodo,
  DEFAULT_WIDGET_STYLE,
  DEFAULT_WORK_TIME,
  deleteTodo,
  describeTodoError,
  hasStarted,
  pinTodoWidget,
  refreshTodos,
  repeatDays,
  saveTodoConfig,
  setTodoCompleted,
  setTodoRepeat,
  setTodoWidgetHidden,
  setTodoWidgetOpacity,
  setTodoWorkTime,
  workTimeProblem,
  styleTodoWidget,
  unpinTodoWidget,
  updateTodo,
  WEEKDAYS,
  wouldChainInCycle,
} from '../lib/todos';
import { OPACITY_STEPS } from '../lib/settings';
import type { Settings } from '../lib/settings';

/** What "App" means for a widget, in the same words as the tray's note. */
function appOpacityNote(settings: Settings | null): string {
  return settings
    ? `App follows the tray opacity, now ${settings.opacity}%.`
    : 'App follows the tray opacity.';
}
import type {
  Todo,
  TodoInput,
  TodosSnapshot,
  TodoWidgetAttention,
  TodoWidgetStyle,
  TodoWorkTime,
} from '../lib/todos';

/** `YYYY-MM-DDTHH:mm` in the user's zone, which is what `datetime-local` expects. */
function localDateTimeInput(timestamp: number): string {
  const date = new Date(timestamp);
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function splitDuration(totalSeconds: number): { hours: number; minutes: number; seconds: number } {
  const safe = Math.max(0, Math.floor(totalSeconds));
  return {
    hours: Math.floor(safe / 3600),
    minutes: Math.floor((safe % 3600) / 60),
    seconds: safe % 60,
  };
}

function localDateTime(timestamp: number): string {
  return new Date(timestamp).toLocaleString(undefined, {
    weekday: 'short',
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
  });
}

function dueText(todo: Todo): string {
  if (!todo.dueAt) return 'No deadline';
  const due = Date.parse(todo.dueAt);
  if (!Number.isFinite(due)) return 'No deadline';
  const text = localDateTime(due);
  return due <= Date.now() ? `Overdue · ${text}` : `Due ${text}`;
}

function startText(todo: Todo): string | null {
  if (!todo.startAt) return null;
  const start = Date.parse(todo.startAt);
  if (!Number.isFinite(start)) return null;
  return start <= Date.now() ? `Started ${localDateTime(start)}` : `Starts ${localDateTime(start)}`;
}

function scheduleText(todo: Todo): string {
  if (todo.isCompleted) return 'Done';
  const start = startText(todo);
  if (todo.scheduleMode === 'none') return start ?? 'No schedule';
  const duration = todo.durationSeconds
    ? ` · ${new Intl.NumberFormat().format(todo.durationSeconds)}s`
    : '';
  return [start, dueText(todo)].filter(Boolean).join(' · ') + duration;
}

interface TodoFormProps {
  initial?: Todo;
  /** The whole list, for the “starts after” picker. */
  todos: Todo[];
  submitLabel: string;
  busy: boolean;
  onSubmit: (input: TodoInput) => Promise<void> | void;
  onCancel: () => void;
}

function TodoForm({ initial, todos, submitLabel, busy, onSubmit, onCancel }: TodoFormProps) {
  const initialDuration = initial?.durationSeconds
    ? splitDuration(initial.durationSeconds)
    : { hours: 0, minutes: 30, seconds: 0 };
  const [title, setTitle] = useState(initial?.title ?? '');
  const [mode, setMode] = useState<'none' | 'duration' | 'until'>(
    initial?.scheduleMode === 'at' ? 'until' : initial?.scheduleMode === 'none' ? 'none' : initial ? 'duration' : 'none',
  );
  const [hours, setHours] = useState(initialDuration.hours);
  const [minutes, setMinutes] = useState(initialDuration.minutes);
  const [seconds, setSeconds] = useState(initialDuration.seconds);
  // The deadline the form started with; an untouched field resends this stored value as is.
  const initialDueAt =
    initial?.dueAt && Number.isFinite(Date.parse(initial.dueAt)) ? initial.dueAt : null;
  const initialTargetText = initialDueAt ? localDateTimeInput(Date.parse(initialDueAt)) : '';
  const [target, setTarget] = useState(initialTargetText);
  // The same `YYYY-MM-DDTHH:mm` the input starts with, so an untouched field compares equal
  // even though the stored ISO value has seconds and milliseconds.
  const initialStartText =
    initial?.startAt && Number.isFinite(Date.parse(initial.startAt))
      ? localDateTimeInput(Date.parse(initial.startAt))
      : '';
  // Empty means no start time, which is different from "the start time it already has".
  const [start, setStart] = useState(initialStartText);
  // The chain link; a chained todo takes its start from the todo it follows instead of
  // from the start field, so the server ignores whatever start time is sent with it.
  const [chainAfter, setChainAfter] = useState(initial?.startAfterId ?? '');
  const chained = chainAfter !== '';
  const predecessor = chained
    ? (todos.find((todo) => todo.id === chainAfter) ?? null)
    : null;
  const predecessorDue =
    predecessor?.dueAt && Number.isFinite(Date.parse(predecessor.dueAt))
      ? predecessor.dueAt
      : null;
  // Chaining after the todo itself, or after one of its followers, would close a loop.
  const chainOptions = todos.filter(
    (todo) => todo.id !== initial?.id && !wouldChainInCycle(todos, initial?.id ?? '', todo.id),
  );
  const [problem, setProblem] = useState<string | null>(null);

  const submit = (): void => {
    const trimmed = title.trim();
    if (!trimmed) {
      setProblem('A todo needs a title.');
      return;
    }
    if (trimmed.length > 300) {
      setProblem('The title is limited to 300 characters.');
      return;
    }

    const startMs = start.trim() ? Date.parse(start) : null;
    if (startMs !== null && !Number.isFinite(startMs)) {
      setProblem('Pick a valid start time, or leave it empty for none.');
      return;
    }
    // An untouched start keeps the stored instant, so its seconds are not truncated away.
    const startAt =
      startMs === null
        ? null
        : start.trim() === initialStartText && initial?.startAt
          ? initial.startAt
          : new Date(startMs).toISOString();
    // Omitting the field keeps the stored chain; `null` detaches this todo from it.
    const startAfterId: string | null | undefined = chained
      ? chainAfter
      : initial?.startAfterId
        ? null
        : undefined;
    // A chained todo does not carry a start time of its own: the server derives it.
    const startField = chained ? {} : { startAt };
    // The start a chained todo will get from the todo it follows, when that one has a deadline.
    const chainedStartMs = predecessorDue ? Date.parse(predecessorDue) : null;

    if (mode === 'none') {
      setProblem(null);
      void onSubmit({ title: trimmed, scheduleMode: 'none', startAfterId, ...startField });
      return;
    }

    if (mode === 'duration') {
      const total = hours * 3600 + minutes * 60 + seconds;
      if (total <= 0) {
        setProblem('Set a duration greater than zero.');
        return;
      }
      // The deadline follows the predecessor's deadline, so the server derives it; only a
      // freestanding todo needs one computed here.
      if (chained) {
        setProblem(null);
        void onSubmit({
          title: trimmed,
          scheduleMode: 'hms',
          durationSeconds: total,
          startAfterId,
        });
        return;
      }
      // A start time anchors the deadline: dueAt is startAt + duration, as the API expects.
      // When neither the start nor the duration changed the stored deadline is resent as is: the
      // API accepts an unchanged deadline even after it passed, which keeps an overdue todo
      // editable. A deadline this form derives, on the other hand, has to be in the future.
      const keptDueAt =
        start.trim() === initialStartText &&
        initial?.durationSeconds != null &&
        initial.durationSeconds === total
          ? initialDueAt
          : null;
      if (!keptDueAt) {
        const dueAt = (startMs ?? Date.now()) + total * 1000;
        if (dueAt <= Date.now()) {
          setProblem(
            'That duration is already over from that start time. Pick a later start, a longer duration, or clear the start.',
          );
          return;
        }
        setProblem(null);
        void onSubmit({
          title: trimmed,
          scheduleMode: 'hms',
          durationSeconds: total,
          dueAt: new Date(dueAt).toISOString(),
          startAt,
        });
        return;
      }
      setProblem(null);
      void onSubmit({
        title: trimmed,
        scheduleMode: 'hms',
        durationSeconds: total,
        dueAt: keptDueAt,
        startAt,
      });
      return;
    }

    // An untouched deadline is resent unchanged so an overdue todo can still be edited.
    if (initialDueAt && target.trim() === initialTargetText) {
      const kept = Date.parse(initialDueAt);
      const earliest = chained ? chainedStartMs : startMs;
      if (earliest !== null && earliest > kept) {
        setProblem('The start time must not be later than the deadline.');
        return;
      }
      setProblem(null);
      void onSubmit({
        title: trimmed,
        scheduleMode: 'at',
        durationSeconds: null,
        dueAt: initialDueAt,
        startAfterId,
        ...startField,
      });
      return;
    }
    const timestamp = Date.parse(target);
    if (!Number.isFinite(timestamp)) {
      setProblem('Pick a date and time.');
      return;
    }
    if (timestamp <= Date.now()) {
      setProblem('Pick a moment in the future.');
      return;
    }
    const earliest = chained ? chainedStartMs : startMs;
    if (earliest !== null && earliest > timestamp) {
      setProblem('The start time must not be later than the deadline.');
      return;
    }
    setProblem(null);
    void onSubmit({
      title: trimmed,
      scheduleMode: 'at',
      durationSeconds: null,
      dueAt: new Date(timestamp).toISOString(),
      startAfterId,
      ...startField,
    });
  };

  return (
    <div className="todos__form">
      <label className="todos__field">
        Title
        <input
          className="settings__input"
          value={title}
          maxLength={300}
          autoComplete="off"
          placeholder="What needs to happen?"
          onChange={(event) => setTitle(event.target.value)}
        />
      </label>

      <label className="todos__field">
        When
        <select
          className="settings__input settings__select"
          value={mode}
          onChange={(event) => setMode(event.target.value as 'none' | 'duration' | 'until')}
        >
          <option value="none">No deadline</option>
          <option value="duration">Count down a duration</option>
          <option value="until">Until a date and time</option>
        </select>
      </label>

      <label className="todos__field">
        Starts after (optional)
        <select
          className="settings__input settings__select"
          value={chainAfter}
          onChange={(event) => setChainAfter(event.target.value)}
        >
          <option value="">Its own start time</option>
          {chainOptions.map((todo) => (
            <option key={todo.id} value={todo.id}>
              {todo.title}
            </option>
          ))}
        </select>
      </label>
      {chained ? (
        <p className="settings__hint">
          {predecessor
            ? predecessorDue
              ? `Starts when “${predecessor.title}” ends (${localDateTime(Date.parse(predecessorDue))}).`
              : `Starts when “${predecessor.title}” ends; that todo has no deadline yet.`
            : 'Starts after another todo.'}
          {mode === 'duration' && predecessorDue
            ? ` This todo then ends ${localDateTime(
                Date.parse(predecessorDue) + (hours * 3600 + minutes * 60 + seconds) * 1000,
              )}.`
            : ''}
          {mode === 'until' ? ' The deadline below still has to be after that start.' : ''}
          {' '}Moving the earlier deadline moves this todo too.
        </p>
      ) : (
        <p className="settings__hint">
          Chain this todo after another one so it begins when that one ends. Editing the
          earlier deadline then shifts the rest of the chain.
        </p>
      )}

      {mode === 'duration' ? (
        <div className="todos__duration">
          <input
            className="settings__input"
            type="number"
            min={0}
            max={999}
            value={hours}
            aria-label="Hours"
            onChange={(event) => setHours(Math.max(0, Math.min(999, Number(event.target.value) || 0)))}
          />
          <span>h</span>
          <input
            className="settings__input"
            type="number"
            min={0}
            max={59}
            value={minutes}
            aria-label="Minutes"
            onChange={(event) => setMinutes(Math.max(0, Math.min(59, Number(event.target.value) || 0)))}
          />
          <span>m</span>
          <input
            className="settings__input"
            type="number"
            min={0}
            max={59}
            value={seconds}
            aria-label="Seconds"
            onChange={(event) => setSeconds(Math.max(0, Math.min(59, Number(event.target.value) || 0)))}
          />
          <span>s</span>
        </div>
      ) : null}

      {mode === 'until' ? (
        <label className="todos__field">
          Deadline (local time)
          <input
            className="settings__input todos__target"
            type="datetime-local"
            min={localDateTimeInput(Date.now())}
            value={target}
            onChange={(event) => setTarget(event.target.value)}
          />
        </label>
      ) : null}

      {chained ? null : (
        <>
          <label className="todos__field">
            Starts (optional, local time)
            <input
              className="settings__input todos__target"
              type="datetime-local"
              value={start}
              onChange={(event) => setStart(event.target.value)}
            />
          </label>
          <p className="settings__hint">
            Leave it empty for no start time. The todo's widget opens by itself when the start
            time arrives.
          </p>
        </>
      )}

      {problem ? <p className="settings__warning">{problem}</p> : null}

      <div className="todos__formActions">
        <button type="button" onClick={submit} disabled={busy}>
          {submitLabel}
        </button>
        <button type="button" onClick={onCancel} disabled={busy}>
          Cancel
        </button>
      </div>
    </div>
  );
}

/**
 * Settings → Todos: the connection, the full CRUD list, and the choice of which todo the
 * desktop countdown widget shows. Todo state is remote, so every failure is reported here
 * and never touches the clock settings.
 */
export default function TodosSection({ heading = true }: { heading?: boolean }) {
  const snapshot = useTodos();
  // The app-wide opacity the widgets picker calls "App" lives in the clock settings.
  const settings = useSettings();
  const { config, todos } = snapshot;

  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(false);
  const [creating, setCreating] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  // JS dialogs are not guaranteed in a Tauri webview, so delete asks inline.
  const [confirmingDelete, setConfirmingDelete] = useState<string | null>(null);

  const [apiUrl, setApiUrl] = useState(config.apiUrl);
  const [apiKey, setApiKey] = useState('');
  const [apiSecret, setApiSecret] = useState('');
  // The style is saved even with no widget open: it is the default for the ones opened later.
  const widgetStyle: TodoWidgetStyle =
    config.lastWidget ?? config.widgets[0] ?? DEFAULT_WIDGET_STYLE;
  const widgetScaleValue = widgetStyle.scale;
  const [widgetScale, setWidgetScale] = useState(widgetScaleValue);

  // The working hours share their state too: a change anywhere reaches every widget.
  const workTime = config.workTime ?? DEFAULT_WORK_TIME;
  const [workStart, setWorkStart] = useState(workTime.start);
  const [workEnd, setWorkEnd] = useState(workTime.end);
  const [workDays, setWorkDays] = useState(workTime.days);
  // A saved snapshot hands over a new array every time, so the days are watched by value.
  const workDaysKey = workTime.days.join(',');

  const [refreshKey, setRefreshKey] = useState(0);

  // The saved URL arrives with the first snapshot, and changes after a save elsewhere.
  useEffect(() => {
    setApiUrl(config.apiUrl);
  }, [config.apiUrl]);

  // The widget size is shared state: follow it when it changes anywhere else.
  useEffect(() => {
    setWidgetScale(widgetScaleValue);
  }, [widgetScaleValue]);

  // A saved work time arrives with the snapshot: keep the inputs in step with it.
  useEffect(() => {
    setWorkStart(workTime.start);
  }, [workTime.start]);

  useEffect(() => {
    setWorkEnd(workTime.end);
  }, [workTime.end]);

  useEffect(() => {
    setWorkDays(workDaysKey ? workDaysKey.split(',').map(Number) : []);
  }, [workDaysKey]);

  // Dragging the slider fires on every pixel; one style write is enough per pause.
  useEffect(() => {
    if (Math.abs(widgetScale - widgetScaleValue) < 0.001) return;
    const timer = window.setTimeout(() => {
      void styleTodoWidget({ scale: widgetScale }).catch((styleError: unknown) => {
        setError(describeTodoError(styleError));
      });
    }, 180);
    return () => window.clearTimeout(timer);
  }, [widgetScale, widgetScaleValue]);

  // The first snapshot arrives asynchronously; only a configured connection may fetch.
  // A failed fetch is a panel error, never a reason to touch the clocks.
  useEffect(() => {
    if (!config.hasCredentials) return;
    let alive = true;
    setLoading(true);
    // The mount shares any refresh a widget just made; the Refresh button always asks.
    refreshTodos(refreshKey > 0)
      .then(() => {
        if (alive) setError(null);
      })
      .catch((fetchError: unknown) => {
        if (alive) setError(describeTodoError(fetchError));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [config.hasCredentials, refreshKey]);

  const mutate = async (action: () => Promise<TodosSnapshot>, success?: string): Promise<boolean> => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await action();
      if (success) setNotice(success);
      return true;
    } catch (actionError) {
      setError(describeTodoError(actionError));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const refresh = (): void => setRefreshKey((key) => key + 1);

  const saveWorkTime = (patch: Partial<TodoWorkTime>): void => {
    void mutate(() => setTodoWorkTime({ ...workTime, ...patch }));
  };

  // A window with no hours, or no day to count them on, leaves the widget on the whole day.
  // Keep the typed choice, warn, and refuse to save it.
  const workTimeWarning = workTime.enabled
    ? workTimeProblem({ ...workTime, start: workStart, end: workEnd, days: workDays })
    : null;

  const saveWorkWindow = (patch: Partial<TodoWorkTime>): void => {
    const draft = { ...workTime, start: workStart, end: workEnd, days: workDays, ...patch };
    if (workTimeProblem(draft)) return;
    saveWorkTime(patch);
  };

  const saveConnection = async (): Promise<void> => {
    const wasConfigured = config.hasCredentials;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await saveTodoConfig({
        apiUrl,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
        apiSecret: apiSecret.trim() ? apiSecret.trim() : undefined,
      });
      setApiKey('');
      setApiSecret('');
      setNotice('Connection saved. The API key and secret are in the OS credential store.');
      if (wasConfigured) await refreshTodos();
    } catch (saveError) {
      setError(describeTodoError(saveError));
    } finally {
      setBusy(false);
    }
  };

  const forgetConnection = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await saveTodoConfig({ clearCredentials: true });
      setNotice('The saved credentials were removed from the OS credential store.');
    } catch (forgetError) {
      setError(describeTodoError(forgetError));
    } finally {
      setBusy(false);
    }
  };

  const removeTodo = async (todo: Todo): Promise<void> => {
    setConfirmingDelete(null);
    await mutate(() => deleteTodo(todo.id), 'Todo deleted.');
  };

  const connection = (
    <div className="todos__connectionFields">
      <label className="todos__field">
        API URL
        <input
          className="settings__input"
          value={apiUrl}
          spellCheck={false}
          autoComplete="off"
          onChange={(event) => setApiUrl(event.target.value)}
        />
      </label>
      <label className="todos__field">
        API key
        <input
          className="settings__input"
          value={apiKey}
          spellCheck={false}
          autoComplete="off"
          placeholder={config.hasCredentials ? 'Saved — leave empty to keep it' : 'x-api-key'}
          onChange={(event) => setApiKey(event.target.value)}
        />
      </label>
      <label className="todos__field">
        API secret
        <input
          className="settings__input"
          type="password"
          autoComplete="new-password"
          placeholder={config.hasCredentials ? 'Saved — leave empty to keep it' : 'x-api-secret'}
          onChange={(event) => setApiSecret(event.target.value)}
        />
      </label>
      <div className="todos__row">
        <button type="button" onClick={() => void saveConnection()} disabled={busy}>
          Save connection
        </button>
        {config.hasCredentials ? (
          <button type="button" onClick={() => void forgetConnection()} disabled={busy}>
            Forget credentials
          </button>
        ) : null}
      </div>
      <p className="settings__hint">
        The key and secret go to the OS credential store (macOS Keychain, Windows Credential
        Manager, Linux Secret Service), never to settings.json or the webview. The API URL and
        the pinned widget live in their own todos.json. The key and secret must be saved
        together; saving a new pair clears the previous list.
      </p>
    </div>
  );

  return (
    <section className="settings__section">
      {heading ? <h2>Todos</h2> : null}

      {config.hasCredentials ? (
        <details className="todos__connection">
          <summary>
            Connected · key {config.keyHint || 'saved'} <span className="todos__change">Change</span>
          </summary>
          {connection}
        </details>
      ) : (
        <>
          <p className="settings__hint">
            Connect the Voca Admin todos API to show your personal todos here and on the desktop.
          </p>
          {connection}
        </>
      )}

      {error ? (
        <p className="settings__warning todos__message" role="alert">
          {error}
        </p>
      ) : null}
      {notice ? (
        <p className="settings__hint todos__message" role="status">
          {notice}
        </p>
      ) : null}

      {config.hasCredentials ? (
        <>
          <div className="todos__workTime">
            <label className="settings__toggle">
              <input
                type="checkbox"
                checked={workTime.enabled}
                disabled={busy}
                onChange={(event) => saveWorkTime({ enabled: event.target.checked })}
              />
              Count work time only
            </label>
            {workTime.enabled ? (
              <>
                <div className="todos__workTimeRow">
                  <label className="todos__field">
                    From
                    <input
                      className="settings__input"
                      type="time"
                      value={workStart}
                      disabled={busy}
                      onChange={(event) => setWorkStart(event.target.value)}
                      onBlur={() => {
                        if (workStart && workStart !== workTime.start) saveWorkWindow({ start: workStart });
                      }}
                    />
                  </label>
                  <label className="todos__field">
                    To
                    <input
                      className="settings__input"
                      type="time"
                      value={workEnd}
                      disabled={busy}
                      onChange={(event) => setWorkEnd(event.target.value)}
                      onBlur={() => {
                        if (workEnd && workEnd !== workTime.end) saveWorkWindow({ end: workEnd });
                      }}
                    />
                  </label>
                </div>
                {workTimeWarning ? (
                  <p className="settings__warning" role="alert">
                    {workTimeWarning}
                  </p>
                ) : null}
                <div className="todos__repeat" role="group" aria-label="Work days">
                  {WEEKDAYS.map((day) => {
                    const on = workDays.includes(day.value);
                    return (
                      <button
                        key={day.value}
                        type="button"
                        className={
                          on ? 'todos__repeatChip todos__repeatChip--on' : 'todos__repeatChip'
                        }
                        aria-pressed={on}
                        disabled={busy}
                        onClick={() => {
                          const days = on
                            ? workDays.filter((value) => value !== day.value)
                            : [...workDays, day.value];
                          // The chip follows the click even when the save is refused, so the
                          // warning and the chips tell the same story.
                          setWorkDays(days);
                          saveWorkWindow({ days });
                        }}
                      >
                        {day.label}
                      </button>
                    );
                  })}
                </div>
                <p className="settings__hint">
                  The widget counts only the hours between From and To on these days, so a todo
                  that runs overnight or over a weekend skips that time. The widget also leaves
                  the desktop outside these hours and comes back when the working day starts.
                </p>
              </>
            ) : (
              <p className="settings__hint">
                The widget counts every hour. Turn this on to count only your working hours.
              </p>
            )}
          </div>

          <div className="todos__bar">
            <span className="todos__count">
              {loading
                ? 'Refreshing…'
                : `${todos.length} ${todos.length === 1 ? 'todo' : 'todos'}${todos.some((todo) => todo.isCompleted) ? ` · ${todos.filter((todo) => todo.isCompleted).length} done` : ''}`}
            </span>
            <span className="todos__barActions">
              <button type="button" onClick={refresh} disabled={busy || loading}>
                Refresh
              </button>
              <button
                type="button"
                onClick={() => setCreating((value) => !value)}
                disabled={busy}
              >
                {creating ? 'Close' : 'New todo'}
              </button>
            </span>
          </div>

          {loading ? (
            <div className="todos__loading" aria-label="Loading todos">
              <span />
            </div>
          ) : null}

          {creating ? (
            <TodoForm
              key="new"
              todos={todos}
              submitLabel="Add todo"
              busy={busy}
              onCancel={() => setCreating(false)}
              onSubmit={async (input) => {
                const ok = await mutate(() => createTodo(input), 'Todo added.');
                if (ok) setCreating(false);
              }}
            />
          ) : null}

          {todos.length === 0 && !loading && !error ? (
            <p className="settings__hint">No todos yet. Add one, or refresh after creating it elsewhere.</p>
          ) : null}

          <ul className="todos__list">
            {todos.map((todo) => {
              const pinned = config.widgets.some((widget) => widget.todoId === todo.id);
              const repeat = repeatDays(config, todo.id);
              const canRepeat = todo.startAt !== null;
              const predecessor = todo.startAfterId
                ? (todos.find((entry) => entry.id === todo.startAfterId) ?? null)
                : null;
              return (
                <li
                  className={todo.isCompleted ? 'todos__item todos__item--done' : 'todos__item'}
                  key={todo.id}
                >
                  <label className="todos__check">
                    <input
                      type="checkbox"
                      checked={todo.isCompleted}
                      disabled={busy}
                      aria-label={`Mark “${todo.title}” as ${todo.isCompleted ? 'not done' : 'done'}`}
                      onChange={(event) => {
                        const completed = event.target.checked;
                        void mutate(
                          () => setTodoCompleted(todo.id, completed),
                          completed ? 'Todo completed.' : 'Todo reopened.',
                        );
                      }}
                    />
                    <span className="todos__title">{todo.title}</span>
                  </label>
                  <span className="todos__schedule">
                    {scheduleText(todo)}
                    {predecessor ? ` · after “${predecessor.title}”` : ''}
                  </span>
                  <div
                    className="todos__repeat"
                    role="group"
                    aria-label={`Repeat “${todo.title}”`}
                    title={canRepeat ? undefined : 'Set a start time to repeat this todo'}
                  >
                    <button
                      type="button"
                      className={
                        repeat.length === 0 ? 'todos__repeatChip todos__repeatChip--on' : 'todos__repeatChip'
                      }
                      aria-pressed={repeat.length === 0}
                      disabled={busy}
                      onClick={() => void mutate(() => setTodoRepeat(todo.id, []))}
                    >
                      Once
                    </button>
                    {WEEKDAYS.map((day) => {
                      const on = repeat.includes(day.value);
                      return (
                        <button
                          key={day.value}
                          type="button"
                          className={
                            on ? 'todos__repeatChip todos__repeatChip--on' : 'todos__repeatChip'
                          }
                          aria-pressed={on}
                          disabled={busy || !canRepeat}
                          onClick={() =>
                            void mutate(() =>
                              setTodoRepeat(
                                todo.id,
                                on
                                  ? repeat.filter((value) => value !== day.value)
                                  : [...repeat, day.value],
                              ),
                            )
                          }
                        >
                          {day.label}
                        </button>
                      );
                    })}
                  </div>
                  <div className="todos__actions">
                    <button
                      type="button"
                      onClick={() => setEditingId(editingId === todo.id ? null : todo.id)}
                      disabled={busy}
                    >
                      {editingId === todo.id ? 'Close' : 'Edit'}
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        pinned
                          ? void mutate(() => unpinTodoWidget(todo.id), 'Widget removed.')
                          : void mutate(() => pinTodoWidget(todo.id), 'Widget pinned to the desktop.')
                      }
                      disabled={busy}
                    >
                      {pinned ? 'Unpin widget' : 'Pin widget'}
                    </button>
                    {confirmingDelete === todo.id ? (
                      <>
                        <button
                          type="button"
                          className="todos__delete"
                          onClick={() => void removeTodo(todo)}
                          disabled={busy}
                        >
                          Confirm delete
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmingDelete(null)}
                          disabled={busy}
                        >
                          Cancel
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        className="todos__delete"
                        onClick={() => setConfirmingDelete(todo.id)}
                        disabled={busy}
                      >
                        Delete
                      </button>
                    )}
                  </div>
                  {editingId === todo.id ? (
                    <TodoForm
                      key={todo.id}
                      initial={todo}
                      todos={todos}
                      submitLabel="Save changes"
                      busy={busy}
                      onCancel={() => setEditingId(null)}
                      onSubmit={async (input) => {
                        const ok = await mutate(() => updateTodo(todo.id, input), 'Todo updated.');
                        if (ok) setEditingId(null);
                      }}
                    />
                  ) : null}
                </li>
              );
            })}
          </ul>
        </>
      ) : null}

      {config.hasCredentials ? (
        <div className="todos__widget">
          <p className="todos__widgetHead">
            Countdown widgets
            <span>
              {config.widgets.length === 0
                ? 'none on the desktop yet'
                : config.widgets.length === 1
                  ? '1 todo on the desktop'
                  : `${config.widgets.length} todos on the desktop`}
            </span>
          </p>
          {config.widgets.length > 0 ? (
            <ul className="todos__widgetList">
              {config.widgets.map((widget) => {
                const todo = todos.find((entry) => entry.id === widget.todoId) ?? null;
                const start = todo?.startAt ? Date.parse(todo.startAt) : NaN;
                const appears =
                  todo && !hasStarted(todo) && Number.isFinite(start)
                    ? ` · appears ${localDateTime(start)}`
                    : '';
                return (
                  <li key={widget.todoId}>
                    <span>
                      {todo ? `${todo.title}${appears}` : 'No longer in the list'}
                      {widget.auto ? ' · automatic' : ''}
                      {widget.hidden ? ' · hidden' : ''}
                    </span>
                    {/* One opacity per widget, so the cards can fade apart. */}
                    <select
                      className="settings__input settings__select todos__widgetOpacity"
                      value={widget.opacity}
                      aria-label={`Opacity of the ${todo ? todo.title : 'todo'} widget`}
                      title={`Opacity of the ${todo ? todo.title : 'todo'} widget`}
                      disabled={busy}
                      onChange={(event) =>
                        void mutate(() =>
                          setTodoWidgetOpacity(widget.todoId, Number(event.target.value)),
                        )
                      }
                    >
                      <option value={0}>App</option>
                      {OPACITY_STEPS.map((value) => (
                        <option key={value} value={value}>
                          {value}%
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      onClick={() =>
                        void mutate(
                          () => setTodoWidgetHidden(widget.todoId, !widget.hidden),
                          widget.hidden ? 'Widget shown.' : 'Widget hidden.',
                        )
                      }
                      disabled={busy}
                    >
                      {widget.hidden ? 'Show' : 'Hide'}
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        void mutate(() => unpinTodoWidget(widget.todoId), 'Widget removed.')
                      }
                      disabled={busy}
                    >
                      Remove
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : null}
          {config.widgets.length > 0 ? (
            <span className="settings__note">{appOpacityNote(settings)}</span>
          ) : null}
          <div className="swatches" role="group" aria-label="Widget colour">
            {DIGITAL_COLORS.map((color) => (
              <button
                key={color.value}
                type="button"
                className="swatches__option"
                style={{ background: color.value }}
                aria-pressed={widgetStyle.color === color.value}
                aria-label={color.label}
                title={color.label}
                onClick={() => void mutate(() => styleTodoWidget({ color: color.value }))}
              />
            ))}
          </div>
          <p className="settings__hint">
            {digitalColorLabel(widgetStyle.color)}. These choices style every countdown widget
            and are saved as the default for widgets that open later. Every widget counts down to
            its todo's deadline and shows a progress bar for its duration. Each row's opacity
            picker fades one widget on its own: App follows the tray's app-wide value, and any
            other choice keeps that widget there while the rest follow the app. A todo with a start
            time opens its own widget when that time arrives; a todo without one waits for Pin
            widget. Pick repeat days to make it come back on each of them, like an alarm.
            Overlapping todos each get a widget, with no count limit. A widget that opens at its
            start time keeps animating until you hover it. Hide keeps a widget saved without
            putting it on the desktop; a hidden widget stays hidden even when its start time
            arrives, until you show it again.
          </p>
          <label className="todos__field">
            Opening animation
            <select
              className="settings__input settings__select"
              value={widgetStyle.attention}
              onChange={(event) =>
                void mutate(() =>
                  styleTodoWidget({ attention: event.target.value as TodoWidgetAttention }),
                )
              }
            >
              <option value="rubberBand">animate__rubberBand</option>
              <option value="jello">animate__jello</option>
              <option value="none">None</option>
            </select>
          </label>
          <div className="settings__range">
            <input
              type="range"
              min={60}
              max={200}
              step={5}
              value={Math.round(widgetScale * 100)}
              aria-label="Widget size"
              onChange={(event) => setWidgetScale(Number(event.target.value) / 100)}
            />
            <output className="settings__rangeValue">{Math.round(widgetScale * 100)}%</output>
          </div>
          <div className="settings__toggles">
            <label className="settings__toggle">
              <input
                type="checkbox"
                checked={widgetStyle.neon}
                onChange={(event) =>
                  void mutate(() => styleTodoWidget({ neon: event.target.checked }))
                }
              />
              Neon glow
            </label>
            <label className="settings__toggle">
              <input
                type="checkbox"
                checked={widgetStyle.backdrop}
                onChange={(event) =>
                  void mutate(() => styleTodoWidget({ backdrop: event.target.checked }))
                }
              />
              Dark backdrop
            </label>
          </div>
        </div>
      ) : null}
    </section>
  );
}
