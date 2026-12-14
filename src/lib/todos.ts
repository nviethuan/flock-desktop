import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

/** Kept in step with `DEFAULT_API_URL` in `src-tauri/src/todos.rs`. */
export const DEFAULT_TODO_API_URL = 'https://www.huannguyen.blog/api/todos';

export const TODO_CHANGED = 'todos://changed';

export type TodoScheduleMode = 'none' | 'seconds' | 'hms' | 'at';

/** Animation played when a widget opens at its todo's `startAt`. */
export type TodoWidgetAttention = 'rubberBand' | 'jello' | 'none';

/** Day chips in the order the panel shows them: Monday first, Sunday last. */
export const WEEKDAYS: { value: number; label: string }[] = [
  { value: 1, label: 'Mon' },
  { value: 2, label: 'Tue' },
  { value: 3, label: 'Wed' },
  { value: 4, label: 'Thu' },
  { value: 5, label: 'Fri' },
  { value: 6, label: 'Sat' },
  { value: 0, label: 'Sun' },
];

/** The fields the API contract guarantees; the server may send more, which is ignored. */
export interface Todo {
  id: string;
  title: string;
  /** ISO-8601 start time; `null` means the todo has no start and needs a manual pin. */
  startAt: string | null;
  /** Id of the todo this one starts after; the server derives `startAt` from its deadline. */
  startAfterId: string | null;
  scheduleMode: TodoScheduleMode;
  durationSeconds: number | null;
  dueAt: string | null;
  isCompleted: boolean;
  createdAt?: string | null;
  updatedAt?: string | null;
}

/**
 * What the panel sends. `hms` and `seconds` carry an absolute `dueAt` computed from their
 * duration, because the server does not derive it from a duration string.
 */
export interface TodoInput {
  title: string;
  scheduleMode: TodoScheduleMode;
  durationSeconds?: number | null;
  dueAt?: string | null;
  /** ISO-8601 start time; `null` clears it. */
  startAt?: string | null;
  /**
   * Id of the todo this one starts after; the server then derives `startAt` (and, in the
   * duration modes, `dueAt`) from that todo. Omit the field on an update to keep the stored
   * chain, send `null` to detach, send an id to chain it.
   */
  startAfterId?: string | null;
}

export interface TodoWidgetSettings {
  todoId: string;
  /** Opened by the todo's `startAt` rather than pinned by the user. */
  auto: boolean;
  /** Hidden from the desktop by its own switch; the start-time check leaves it closed. */
  hidden: boolean;
  /** Size factor for the whole widget (0.6–2). */
  scale: number;
  /**
   * This widget's own opacity from `OPACITY_STEPS` in `lib/settings.ts`, so widgets can
   * fade apart. Zero means "follow the app-wide opacity".
   */
  opacity: number;
  /** Opening animation for an automatically shown widget. */
  attention: TodoWidgetAttention;
  /** True until the user first hovers the widget that just opened. */
  attentionPending: boolean;
  x: number | null;
  y: number | null;
  /** `#rrggbb`, from `DIGITAL_COLORS` in `lib/colors.ts`. */
  color: string;
  neon: boolean;
  backdrop: boolean;
}

/** The look every widget shares, and the default for widgets opened later. */
export interface TodoWidgetStyle {
  scale: number;
  attention: TodoWidgetAttention;
  color: string;
  neon: boolean;
  backdrop: boolean;
}

/** Shown before the first choice is saved; mirrors `TodoWidgetSettings::default()` in Rust. */
export const DEFAULT_WIDGET_STYLE: TodoWidgetStyle = {
  scale: 1,
  attention: 'rubberBand',
  color: '#f3f7ff',
  neon: false,
  backdrop: true,
};

/**
 * The working hours a countdown counts in: off means every hour of every day counts.
 * Mirrors `TodoWorkTime` in `src-tauri/src/todos.rs`.
 */
export interface TodoWorkTime {
  enabled: boolean;
  /** Local `HH:MM` the working day starts. */
  start: string;
  /** Local `HH:MM` the working day ends. */
  end: string;
  /** Local weekdays that count, `0` = Sunday … `6` = Saturday. */
  days: number[];
}

/** Shown before the first choice is saved; mirrors `TodoWorkTime::default()` in Rust. */
export const DEFAULT_WORK_TIME: TodoWorkTime = {
  enabled: false,
  start: '08:00',
  end: '17:00',
  days: [1, 2, 3, 4, 5],
};

/** A todo that comes back on the same local weekdays, like an alarm. */
export interface TodoRepeat {
  todoId: string;
  /** Local weekdays, `0` = Sunday … `6` = Saturday; empty means “once”. */
  days: number[];
}

export interface TodoConfig {
  apiUrl: string;
  /** Last characters of the saved key id, for display only. */
  keyHint: string;
  hasCredentials: boolean;
  /** Every widget on the desktop, one per todo; there is no count limit. */
  widgets: TodoWidgetSettings[];
  /** The saved look, kept even with no widget open, for the widgets opened later. */
  lastWidget: TodoWidgetSettings | null;
  /** Weekday loops; a todo without an entry runs once. */
  repeats: TodoRepeat[];
  /** The working hours the countdown counts in, when the user turns it on. */
  workTime: TodoWorkTime;
}

export interface TodosSnapshot {
  config: TodoConfig;
  todos: Todo[];
}

export interface TodoConfigPatch {
  apiUrl?: string;
  apiKey?: string;
  apiSecret?: string;
  clearCredentials?: boolean;
}

export interface TodoWidgetPatch {
  color?: string;
  neon?: boolean;
  backdrop?: boolean;
  scale?: number;
  attention?: TodoWidgetAttention;
}

/** Errors arrive as `{ status, message }` from Rust; 0 means local/transport. */
export class TodosError extends Error {
  readonly status: number;

  constructor(message: string, status = 0) {
    super(message);
    this.name = 'TodosError';
    this.status = status;
  }
}

function toTodosError(error: unknown): TodosError {
  if (error instanceof TodosError) return error;
  if (error && typeof error === 'object' && 'message' in error) {
    const message = String((error as { message: unknown }).message);
    const status = Number((error as { status?: unknown }).status ?? 0);
    return new TodosError(message, Number.isFinite(status) ? status : 0);
  }
  if (typeof error === 'string') return new TodosError(error);
  return new TodosError('The todos request failed.');
}

const EMPTY: TodosSnapshot = {
  config: {
    apiUrl: DEFAULT_TODO_API_URL,
    keyHint: '',
    hasCredentials: false,
    widgets: [],
    lastWidget: null,
    repeats: [],
    workTime: DEFAULT_WORK_TIME,
  },
  todos: [],
};

let snapshot: TodosSnapshot = EMPTY;
let ready: Promise<void> | null = null;
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of [...listeners]) listener();
}

function publish(next: TodosSnapshot): TodosSnapshot {
  snapshot = next;
  notify();
  return next;
}

/** Stable snapshot for `useSyncExternalStore`; safe to read before the first fetch. */
export function getTodosSnapshot(): TodosSnapshot {
  return snapshot;
}

export function subscribeTodos(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * Resolves once the event listener is attached and the Rust-side config/list cache has been
 * published. Remote errors are not part of this step: an offline API must never block the
 * panel or the widget.
 */
export function todosReady(): Promise<void> {
  ready ??= (async () => {
    try {
      await listen<TodosSnapshot>(TODO_CHANGED, (event) => {
        publish(event.payload);
      });
      publish(await invoke<TodosSnapshot>('todos_snapshot'));
    } catch {
      // A plain browser (npm run dev without Tauri) has no commands; keep the empty view.
      publish(EMPTY);
    }
  })();
  return ready;
}

async function run(
  command: string,
  args?: Record<string, unknown>,
): Promise<TodosSnapshot> {
  try {
    return publish(await invoke<TodosSnapshot>(command, args));
  } catch (error) {
    throw toTodosError(error);
  }
}

/** Saves the API URL and/or a new key+secret pair; the secret is stored in the OS keychain. */
export async function saveTodoConfig(patch: TodoConfigPatch): Promise<TodosSnapshot> {
  return run('todos_set_config', { patch });
}

/**
 * Fetches the list. `force` skips the shared-refresh short circuit; windows opening together
 * only trigger one request, and the rest receive the list through `todos://changed`.
 * Throws `TodosError` with the API's status and a readable message.
 */
export async function refreshTodos(force = false): Promise<TodosSnapshot> {
  return run('todos_refresh', { force });
}

export async function createTodo(input: TodoInput): Promise<TodosSnapshot> {
  return run('todos_create', { input });
}

export async function updateTodo(id: string, input: TodoInput): Promise<TodosSnapshot> {
  return run('todos_update', { id, input });
}

/** Completion has its own minimal PATCH shape in the API. */
export async function setTodoCompleted(
  id: string,
  isCompleted: boolean,
): Promise<TodosSnapshot> {
  return run('todos_set_completed', { id, isCompleted });
}

export async function deleteTodo(id: string): Promise<TodosSnapshot> {
  return run('todos_delete', { id });
}

/** Creates (or re-shows) the always-on-top countdown widget for one todo. */
export async function pinTodoWidget(todoId: string): Promise<TodosSnapshot> {
  return run('todo_widget_pin', { todoId });
}

export async function unpinTodoWidget(todoId: string): Promise<TodosSnapshot> {
  return run('todo_widget_unpin', { todoId });
}

/**
 * Hides or shows one widget without removing it: its look, spot and todo stay saved, and a
 * hidden widget is not reopened by the todo's `startAt`.
 */
export async function setTodoWidgetHidden(
  todoId: string,
  hidden: boolean,
): Promise<TodosSnapshot> {
  return run('todo_widget_hidden', { todoId, hidden });
}

/**
 * Sets the local weekdays a todo comes back on, or `[]` for “once”. Like an alarm, a loop
 * opens the widget at its start time on each selected day, from its first `startAt` on.
 */
export async function setTodoRepeat(todoId: string, days: number[]): Promise<TodosSnapshot> {
  return run('todo_set_repeat', { todoId, days });
}

/** Saves the Work time switch, its hours and its weekdays. */
export async function setTodoWorkTime(workTime: TodoWorkTime): Promise<TodosSnapshot> {
  return run('todos_set_work_time', { workTime });
}

export async function styleTodoWidget(patch: TodoWidgetPatch): Promise<TodosSnapshot> {
  return run('todo_widget_style', { patch });
}

/** Sets one widget's opacity; `0` puts it back on the app-wide opacity. */
export async function setTodoWidgetOpacity(
  todoId: string,
  opacity: number,
): Promise<TodosSnapshot> {
  return run('todo_widget_opacity', { todoId, opacity });
}

/** Stops the opening animation of one widget once the user has hovered it. */
export async function acknowledgeTodoWidgetAttention(todoId: string): Promise<TodosSnapshot> {
  return run('todo_widget_attention', { todoId });
}

export function describeTodoError(error: unknown): string {
  return toTodosError(error).message;
}

/** The todo this one starts after, when it is still in the list. */
export function chainPredecessor(todos: Todo[], todo: Todo): Todo | null {
  if (!todo.startAfterId) return null;
  return todos.find((entry) => entry.id === todo.startAfterId) ?? null;
}

/**
 * Whether chaining `todoId` after `candidateId` would close a loop: the candidate is the todo
 * itself or one of its own followers, which the API rejects. The panel hides those choices.
 */
export function wouldChainInCycle(
  todos: Todo[],
  todoId: string,
  candidateId: string,
): boolean {
  const seen = new Set<string>();
  let current: string | null = candidateId;
  while (current) {
    if (current === todoId) return true;
    if (seen.has(current)) return false;
    seen.add(current);
    current = todos.find((todo) => todo.id === current)?.startAfterId ?? null;
  }
  return false;
}

/** `startAt` in milliseconds, or `null` when the todo has no start time. */
export function startAtMs(todo: Todo): number | null {
  if (!todo.startAt) return null;
  const start = Date.parse(todo.startAt);
  return Number.isFinite(start) ? start : null;
}

/** Whether the widget may show this todo now: no start time, or its start has arrived. */
export function hasStarted(todo: Todo, now = Date.now()): boolean {
  const start = startAtMs(todo);
  return start === null || start <= now;
}

/** The weekdays this todo loops on; empty means it runs once. */
export function repeatDays(config: TodoConfig, todoId: string): number[] {
  return config.repeats.find((entry) => entry.todoId === todoId)?.days ?? [];
}

/**
 * `now` shifted by `dayOffset` days (negative for past days) and set to `anchor`'s local time
 * of day, or `null` when that time does not exist on that day. A spring-forward day has no
 * 02:30, and `setHours` would slide it to 03:30; `local_moment` in `src-tauri/src/todos.rs`
 * has no moment for it either, so a loop skips that day instead of naming a time it never
 * opened at.
 */
function anchorOnDay(now: number, dayOffset: number, anchor: Date): Date | null {
  const candidate = new Date(now);
  candidate.setDate(candidate.getDate() + dayOffset);
  candidate.setHours(
    anchor.getHours(),
    anchor.getMinutes(),
    anchor.getSeconds(),
    anchor.getMilliseconds(),
  );
  const exists =
    candidate.getHours() === anchor.getHours() &&
    candidate.getMinutes() === anchor.getMinutes() &&
    candidate.getSeconds() === anchor.getSeconds() &&
    candidate.getMilliseconds() === anchor.getMilliseconds();
  return exists ? candidate : null;
}

/**
 * The latest moment a repeating todo should have opened at: its `startAt` weekday and time
 * of day, moved to the most recent selected day. `null` before the first one.
 */
export function occurrenceMs(todo: Todo, days: number[], now = Date.now()): number | null {
  const start = startAtMs(todo);
  if (start === null) return null;
  if (days.length === 0) return start <= now ? start : null;
  const anchor = new Date(start);
  let latest: number | null = null;
  for (let back = 0; back <= 6; back += 1) {
    const candidate = anchorOnDay(now, -back, anchor);
    if (candidate === null) continue;
    const at = candidate.getTime();
    if (at > now || at < start || !days.includes(candidate.getDay())) continue;
    if (latest === null || at > latest) latest = at;
  }
  return latest;
}

/**
 * The first moment after `now` this repeating todo opens again: the next selected weekday at
 * its local time of day. `null` for a todo that runs once, or one with no anchor. Mirrors
 * `next_occurrence` in `src-tauri/src/todos.rs`.
 */
export function nextOccurrenceMs(todo: Todo, days: number[], now = Date.now()): number | null {
  if (days.length === 0) return null;
  const first = startAtMs(todo);
  if (first === null) return null;
  const anchor = new Date(first);
  let earliest: number | null = null;
  // A week ahead, not six days: with one selected weekday the next occurrence is seven
  // days out, and stopping at six would report “no next occurrence”.
  for (let ahead = 0; ahead <= 7; ahead += 1) {
    const candidate = anchorOnDay(now, ahead, anchor);
    if (candidate === null) continue;
    const at = candidate.getTime();
    if (at <= now || at < first || !days.includes(candidate.getDay())) continue;
    if (earliest === null || at < earliest) earliest = at;
  }
  return earliest;
}

/**
 * The todo as the current occurrence shows it: a loop counts down again each time it opens
 * (the deadline keeps its distance from the start), instead of showing last week's overdue
 * deadline. A todo that runs once, or has not come round yet, is returned unchanged.
 */
export function withRepeatTiming(todo: Todo, days: number[], now = Date.now()): Todo {
  if (days.length === 0) return todo;
  const start = startAtMs(todo);
  const at = occurrenceMs(todo, days, now);
  if (start === null || at === null) return todo;
  const due = todo.dueAt ? Date.parse(todo.dueAt) : NaN;
  const shifted = Number.isFinite(due) ? due + (at - start) : NaN;
  return {
    ...todo,
    startAt: new Date(at).toISOString(),
    dueAt: Number.isFinite(shifted) ? new Date(shifted).toISOString() : todo.dueAt,
  };
}

/** Milliseconds left until the deadline; negative when overdue, `null` without a deadline. */
export function remainingMs(todo: Todo, now = Date.now()): number | null {
  if (!todo.dueAt) return null;
  const due = Date.parse(todo.dueAt);
  return Number.isFinite(due) ? due - now : null;
}

/** Minutes after local midnight for an `HH:MM` value, or `null` when it is not one. */
function clockMinutes(value: string): number | null {
  const match = /^(\d{2}):(\d{2})$/.exec(value.trim());
  if (!match) return null;
  const hours = Number(match[1]);
  const minutes = Number(match[2]);
  if (hours > 23 || minutes > 59) return null;
  return hours * 60 + minutes;
}

/** `day`'s local time of day in milliseconds. */
function atLocalMinutes(day: Date, minutes: number): number {
  const at = new Date(day);
  at.setHours(Math.floor(minutes / 60), minutes % 60, 0, 0);
  return at.getTime();
}

/**
 * Why the working hours cannot be used, or `null` when they can. A window that ends before it
 * starts holds no hours, and the widget would quietly fall back to the whole day.
 */
export function workTimeProblem(workTime: TodoWorkTime): string | null {
  if (!workTime.enabled) return null;
  const from = clockMinutes(workTime.start);
  const to = clockMinutes(workTime.end);
  if (from === null || to === null) return 'Set both work time hours as HH:MM.';
  if (from >= to) return 'The work time must end after it starts.';
  if (workTime.days.length === 0) return 'Pick at least one work day.';
  return null;
}

/**
 * The moment `span` milliseconds of working time before `due`. A todo that only has a duration
 * gets a start the working hours can be measured from. `null` when the window is unusable.
 */
export function workTimeStartBefore(
  due: number,
  span: number,
  workTime: TodoWorkTime,
): number | null {
  if (span <= 0) return due;
  const from = clockMinutes(workTime.start);
  const to = clockMinutes(workTime.end);
  if (from === null || to === null || to <= from || workTime.days.length === 0) return null;
  const day = new Date(due);
  day.setHours(0, 0, 0, 0);
  let left = span;
  // One day at a time, backwards: a long span walks back over every working day it covers.
  for (let offset = 0; offset <= 366; offset += 1) {
    const today = new Date(day);
    today.setDate(today.getDate() - offset);
    if (!workTime.days.includes(today.getDay())) continue;
    const windowStart = atLocalMinutes(today, from);
    const windowEnd = Math.min(atLocalMinutes(today, to), due);
    const length = Math.max(0, windowEnd - windowStart);
    if (length <= 0) continue;
    if (length >= left) return windowEnd - left;
    left -= length;
  }
  return null;
}

/** Working milliseconds between `from` and `to`, which must be in order. One day at a time. */
function workingBetween(
  from: number,
  to: number,
  startMinutes: number,
  endMinutes: number,
  days: number[],
): number {
  const day = new Date(from);
  day.setHours(0, 0, 0, 0);
  let total = 0;
  for (let offset = 0; offset <= 366; offset += 1) {
    const today = new Date(day);
    today.setDate(today.getDate() + offset);
    if (today.getTime() > to) break;
    if (!days.includes(today.getDay())) continue;
    const windowStart = atLocalMinutes(today, startMinutes);
    const windowEnd = atLocalMinutes(today, endMinutes);
    total += Math.max(0, Math.min(windowEnd, to) - Math.max(windowStart, from));
  }
  return total;
}

/**
 * Milliseconds in the working hours between `now` and `due`, or `null` when Work time is off
 * and the caller counts the wall clock instead. Only the hours inside an on-day window count,
 * so a todo that spans a night or a weekend counts just the hours the user works. A deadline
 * already gone counts back over the working hours it passed, so a negative number still pairs
 * with the progress bar standing at its end.
 */
export function workTimeRemainingMs(
  now: number,
  due: number,
  workTime: TodoWorkTime | undefined,
): number | null {
  if (!workTime?.enabled || workTime.days.length === 0) return null;
  const from = clockMinutes(workTime.start);
  const to = clockMinutes(workTime.end);
  if (from === null || to === null || to <= from) return null;
  if (due <= now) return -workingBetween(due, now, from, to, workTime.days);
  return workingBetween(now, due, from, to, workTime.days);
}

/** `HH:MM:SS`, or `Nd HH:MM:SS` for deadlines more than a day away. */
export function formatRemaining(ms: number): string {
  const total = Math.max(0, Math.floor(Math.abs(ms) / 1000));
  const days = Math.floor(total / 86400);
  const hours = Math.floor((total % 86400) / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const pad = (value: number) => String(value).padStart(2, '0');
  const clock = `${pad(hours)}:${pad(minutes)}:${pad(seconds)}`;
  return days > 0 ? `${days}d ${clock}` : clock;
}

/**
 * 0-100 for the widget progress bar, or `null` when the todo has no duration to measure.
 * With Work time on, the bar spans the working hours the todo runs through, so it matches the
 * countdown above it; the working hours still left take the place of the wall-clock ones.
 */
export function todoProgress(
  todo: Todo,
  now = Date.now(),
  workTime?: TodoWorkTime,
): number | null {
  const remaining = remainingMs(todo, now);
  if (remaining === null) return null;
  if (workTime?.enabled) {
    const due = Date.parse(todo.dueAt as string);
    const duration = todo.durationSeconds;
    // A todo without a start time still has a span: its duration reaches back from the
    // deadline, so the bar counts the same working hours as the number above it.
    const start =
      startAtMs(todo) ??
      (duration && duration > 0 ? workTimeStartBefore(due, duration * 1000, workTime) : null);
    const total =
      start === null ? null : Math.abs(workTimeRemainingMs(start, due, workTime) ?? 0) || null;
    const left = workTimeRemainingMs(now, due, workTime);
    // No working hours at all in the todo's span: there is nothing to put on a bar.
    if (total !== null && left !== null && total > 0) {
      const progress = 1 - left / total;
      return Math.min(1, Math.max(0, progress)) * 100;
    }
  }
  const total = todo.durationSeconds;
  if (!total || total <= 0) return null;
  const progress = 1 - remaining / (total * 1000);
  return Math.min(1, Math.max(0, progress)) * 100;
}
