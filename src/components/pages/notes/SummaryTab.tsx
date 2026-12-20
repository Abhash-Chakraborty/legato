import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { toast } from "sonner";
import {
  ArrowUp,
  ChevronDown,
  Copy,
  FileText,
  Languages,
  Loader2,
  Mail,
  Play,
  RotateCw,
  Users,
} from "@/icons";
import {
  commands,
  type AiStatus,
  type AiStatusKind,
  type Note,
  type NoteShot,
} from "@/bindings";
import { ShotThumb, ShotViewer, useNotesFolder } from "../../notes/NoteShots";
import { useSettings } from "../../../hooks/useSettings";
import { describeAi } from "../../../lib/utils/aiStatus";
import { useAiStore, watchAi } from "../../../stores/aiStore";
import { useNavStore } from "../../../stores/navStore";
import { Button } from "../../ui/Button";
import { ActionMenu } from "../../ui/ActionMenu";
import { answerParts, peopleGroups } from "../../notes/notes";

/** "Switch the workers: the code predates…" as a bold title and the rest. */
const splitTitle = (text: string): [string | null, string] => {
  const at = text.indexOf(": ");
  if (at < 0) return [null, text];
  const title = text.slice(0, at);
  const rest = text.slice(at + 2).trim();
  if (!rest || title.length > 60 || /[.!?]/.test(title)) return [null, text];
  return [title.trim(), rest];
};

export const Titled: React.FC<{ text: string }> = ({ text }) => {
  const [title, rest] = splitTitle(text);
  return title ? (
    <span>
      <span className="font-medium text-text">{title}</span>
      <span className="text-text-2">: {rest}</span>
    </span>
  ) : (
    <span>{rest}</span>
  );
};

/** The kinds of meeting a summary can be shaped for, as in
 *  `notes_rules::MEETING_KINDS`. */
const KINDS = [
  "team",
  "one_on_one",
  "sales",
  "interview",
  "client",
  "executive",
  "lecture",
  "catch_up",
  "memo",
  "other",
] as const;

/** The kind the summary was written for, and a menu to write it again for
 *  another. */
const KindPicker: React.FC<{
  kind: string;
  disabled: boolean;
  onPick: (kind: string) => void;
}> = ({ kind, disabled, onPick }) => {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLButtonElement>(null);
  return (
    <div className="relative inline-block">
      <button
        ref={opener}
        type="button"
        disabled={disabled}
        onClick={() => setOpen(!open)}
        aria-haspopup="menu"
        aria-expanded={open}
        title={t("notes.summary.kind")}
        className="inline-flex h-7 items-center gap-1 rounded-full border border-line px-3 text-[13px] text-text-2 transition-colors duration-[var(--dur-1)] hover:bg-surface-2 hover:text-text hover:duration-0 active:scale-[0.97] disabled:opacity-60"
      >
        {t(`notes.summary.kinds.${kind}`)}
        <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
      </button>
      {open && (
        <ActionMenu
          label={t("notes.summary.kind")}
          items={KINDS.map((id) => ({
            id,
            label: t(`notes.summary.kinds.${id}`),
            checked: id === kind,
            onSelect: () => {
              setOpen(false);
              if (id !== kind) onPick(id);
            },
          }))}
          onClose={(restore) => {
            setOpen(false);
            if (restore) opener.current?.focus();
          }}
          className="start-0 top-full mt-1"
        />
      )}
    </div>
  );
};

/** The languages a summary can be written in besides the conversation's
 *  own, as in `notes_rules::SUMMARY_LANGUAGES`. */
const LANGUAGES = [
  "en",
  "es",
  "fr",
  "de",
  "pt",
  "it",
  "nl",
  "hi",
  "ja",
  "ko",
  "zh",
] as const;

/** The language the summary is written in, and a menu to write it again
 *  in another. `language` is null for the conversation's own. */
const LanguagePicker: React.FC<{
  language: string | null;
  disabled: boolean;
  onPick: (language: string | null) => void;
}> = ({ language, disabled, onPick }) => {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLButtonElement>(null);
  const current = (LANGUAGES as readonly string[]).includes(language ?? "")
    ? language
    : null;
  const name = t(`notes.summary.languages.${current ?? "auto"}`);
  const pick = (next: string | null) => {
    setOpen(false);
    if (next !== current) onPick(next);
  };
  return (
    <div className="relative inline-block">
      <button
        ref={opener}
        type="button"
        disabled={disabled}
        onClick={() => setOpen(!open)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={t("notes.summary.languageIs", { language: name })}
        title={t("notes.summary.language")}
        className="inline-flex h-7 items-center gap-1.5 rounded-full border border-line px-3 text-[13px] text-text-2 transition-colors duration-[var(--dur-1)] hover:bg-surface-2 hover:text-text hover:duration-0 active:scale-[0.97] disabled:opacity-60"
      >
        <Languages className="h-3.5 w-3.5 text-text-3" aria-hidden="true" />
        {name}
        <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
      </button>
      {open && (
        <ActionMenu
          label={t("notes.summary.language")}
          items={[
            {
              id: "auto",
              label: t("notes.summary.languages.auto"),
              checked: current === null,
              onSelect: () => pick(null),
            },
            "separator",
            ...LANGUAGES.map((id) => ({
              id,
              label: t(`notes.summary.languages.${id}`),
              checked: id === current,
              onSelect: () => pick(id),
            })),
          ]}
          onClose={(restore) => {
            setOpen(false);
            if (restore) opener.current?.focus();
          }}
          className="start-0 top-full mt-1"
        />
      )}
    </div>
  );
};

const clock = (ms: number) => {
  const s = Math.floor(ms / 1000);
  const h = Math.floor(s / 3600);
  const m = Math.floor(s / 60) % 60;
  const sec = String(s % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${sec}` : `${m}:${sec}`;
};

/** Why a note has no summary, or why Ask can't answer, in words; `fix`
 *  opens Settings › AI. */
export const problemText = (
  code: string,
  status: AiStatus | null,
  t: TFunction,
): { text: string; fix: boolean } => {
  switch (code) {
    case "short":
      return { text: t("notes.summary.short"), fix: false };
    case "empty":
      return { text: t("notes.ask.empty"), fix: false };
    case "off":
      return { text: t("notes.summary.off"), fix: true };
    case "none":
      return { text: t("notes.summary.none"), fix: true };
    case "recording":
      return { text: t("notes.summary.recording"), fix: false };
    case "nosummary":
      return { text: t("notes.followUp.noSummary"), fix: false };
    default: {
      if (!status) return { text: t("notes.summary.failed"), fix: false };
      const line = describeAi({ ...status, kind: code as AiStatusKind }, t);
      return { text: line.text, fix: line.action === "fix" };
    }
  }
};

const QUESTIONS = {
  meeting: ["promised", "blocked", "owners"],
  memo: ["points", "todo"],
} as const;

/** Ask about this note: a question, a few to start from, and the answer
 *  with its times, which open the transcript there. */
const Ask: React.FC<{
  note: Note;
  ready: boolean;
  onTime: (ms: number) => void;
}> = ({ note, ready, onTime }) => {
  const { t } = useTranslation();
  const status = useAiStore((s) => s.status);
  const go = useNavStore((s) => s.go);
  const [question, setQuestion] = useState("");
  const [asked, setAsked] = useState<string | null>(null);
  const [answer, setAnswer] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLInputElement>(null);

  const ask = async (text: string) => {
    const q = text.trim();
    if (!q || busy) return;
    setBusy(true);
    setAsked(q);
    setAnswer(null);
    setProblem(null);
    const result = await commands
      .askNote(note.id, q)
      .catch((e) => ({ status: "error" as const, error: String(e) }));
    setBusy(false);
    if (result.status === "ok") {
      setAnswer(result.data);
      setQuestion("");
    } else setProblem(result.error);
  };

  const issue = problem ? problemText(problem, status, t) : null;

  return (
    <section aria-labelledby={`ask-${note.id}`} className="mt-8">
      <h3 id={`ask-${note.id}`} className="mb-2.5 text-sm font-medium">
        {t("notes.ask.title")}
      </h3>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          ask(question);
        }}
        className="relative"
      >
        <input
          ref={ref}
          value={question}
          onChange={(e) => setQuestion(e.target.value)}
          disabled={!ready}
          placeholder={t("notes.ask.placeholder")}
          aria-label={t("notes.ask.title")}
          className="input w-full pe-11"
        />
        <button
          type="submit"
          disabled={!ready || busy || !question.trim()}
          aria-label={t("notes.ask.send")}
          title={t("notes.ask.send")}
          className="absolute end-1.5 top-1/2 grid h-7 w-7 -translate-y-1/2 place-items-center rounded-[var(--r-sm)] bg-teal-fill text-white transition-colors duration-[var(--dur-1)] hover:bg-teal-fill-hover disabled:bg-surface-3 disabled:text-text-4"
        >
          <ArrowUp className="h-4 w-4" aria-hidden="true" />
        </button>
      </form>
      {ready && (
        <div className="mt-2.5 flex flex-wrap gap-1.5">
          {QUESTIONS[note.kind].map((id) => (
            <button
              key={id}
              type="button"
              disabled={busy}
              onClick={() => ask(t(`notes.ask.q.${id}`))}
              className="h-7 rounded-full border border-line px-3 text-[13px] text-text-2 transition-colors duration-[var(--dur-1)] hover:bg-surface-2 hover:text-text hover:duration-0 active:scale-[0.97] disabled:opacity-60"
            >
              {t(`notes.ask.q.${id}`)}
            </button>
          ))}
        </div>
      )}
      {asked && (
        <div className="mt-4 rounded-[var(--r-md)] bg-surface-2 px-4 py-3">
          <p className="text-[13px] font-medium text-text-2">{asked}</p>
          <div aria-live="polite" className="mt-1.5 text-sm leading-relaxed">
            {busy ? (
              <span className="inline-flex items-center gap-2 text-text-3">
                <Loader2
                  className="h-3.5 w-3.5 animate-spin"
                  aria-hidden="true"
                />
                {t("notes.ask.thinking")}
              </span>
            ) : issue ? (
              <span className="text-danger">
                {issue.text}
                {issue.fix && (
                  <>
                    {" "}
                    <button
                      type="button"
                      onClick={() => go("settings", "ai")}
                      className="font-medium text-teal-700 underline-offset-2 hover:underline"
                    >
                      {t("notes.summary.openAi")}
                    </button>
                  </>
                )}
              </span>
            ) : (
              answer !== null &&
              answerParts(answer).map((part, i) =>
                part.kind === "text" ? (
                  <span key={i} className="whitespace-pre-wrap">
                    {part.text}
                  </span>
                ) : (
                  <button
                    key={i}
                    type="button"
                    onClick={() => onTime(part.ms)}
                    title={t("notes.ask.jump", { time: part.label })}
                    className="mx-0.5 rounded-[var(--r-xs)] bg-teal-50 px-1 text-[13px] font-medium tabular-nums text-teal-700 hover:bg-teal-100"
                  >
                    {part.label}
                  </button>
                ),
              )
            )}
          </div>
        </div>
      )}
    </section>
  );
};

interface SummaryTabProps {
  note: Note;
  onCopy: () => void;
  onTime: (ms: number) => void;
  /** Plays the recording from a detail's time, when there is audio. */
  onPlay?: (ms: number) => void;
  onCopyFormatted: () => void;
  onShowTranscript: () => void;
}

/** The summary, decisions and action items your AI wrote, Regenerate, and
 *  Ask about this note. */
export const SummaryTab: React.FC<SummaryTabProps> = ({
  note,
  onCopy,
  onTime,
  onPlay,
  onCopyFormatted,
  onShowTranscript,
}) => {
  const { t } = useTranslation();
  const status = useAiStore((s) => s.status);
  const go = useNavStore((s) => s.go);
  const { settings } = useSettings();
  const [regenerating, setRegenerating] = useState(false);
  /** The language a rewrite asked for, while it's written; null for the
   *  conversation's own. */
  const [rewritingIn, setRewritingIn] = useState<string | null | undefined>(
    undefined,
  );
  const [drafting, setDrafting] = useState(false);
  const [done, setDone] = useState<Record<number, boolean>>({});
  const [openShot, setOpenShot] = useState<number | null>(null);
  const dir = useNotesFolder();

  useEffect(watchAi, []);
  useEffect(() => setDone({}), [note.id, note.summary_at]);

  const enabled = settings?.ai_notes_enabled ?? true;
  const hasAi = !!status && status.kind !== "none";
  const summarising = note.status === "summarising" || regenerating;
  const hasSummary = !!note.summary.trim();
  const transcribing =
    note.status === "recording" || note.status === "transcribing";
  // No saved error, but no AI to ask either.
  const code =
    note.summary_error ?? (!enabled ? "off" : !hasAi ? "none" : null);
  const issue = code ? problemText(code, status, t) : null;
  // What your AI needs now, not when the summary failed: a key replaced
  // since then shouldn't leave the note with nothing to press.
  const needsSetup =
    !enabled || !hasAi || describeAi(status, t).action === "fix";
  const canSummarise = enabled && hasAi && note.lines > 0;

  const regenerate = async () => {
    if (regenerating) return;
    setRegenerating(true);
    const result = await commands
      .summariseNote(note.id)
      .catch((e) => ({ status: "error" as const, error: String(e) }));
    setRegenerating(false);
    // Codes such as "unreachable" are saved on the note and shown inline.
    if (result.status === "error" && !/^[a-z_]+$/.test(result.error))
      toast.error(t("notes.toast.summaryFailed"), {
        description: result.error,
      });
  };

  const rewriteAs = async (kind: string) => {
    if (regenerating) return;
    setRegenerating(true);
    const result = await commands
      .summariseNoteAs(note.id, kind)
      .catch((e) => ({ status: "error" as const, error: String(e) }));
    setRegenerating(false);
    if (result.status === "error" && !/^[a-z_]+$/.test(result.error))
      toast.error(t("notes.toast.summaryFailed"), {
        description: result.error,
      });
  };

  const rewriteIn = async (language: string | null) => {
    if (regenerating) return;
    setRegenerating(true);
    setRewritingIn(language);
    const result = await commands
      .summariseNoteIn(note.id, language)
      .catch((e) => ({ status: "error" as const, error: String(e) }));
    setRegenerating(false);
    setRewritingIn(undefined);
    if (result.status === "error" && !/^[a-z_]+$/.test(result.error))
      toast.error(t("notes.toast.summaryFailed"), {
        description: result.error,
      });
  };

  const draft = async () => {
    if (drafting) return;
    setDrafting(true);
    const result = await commands
      .draftNoteFollowUp(note.id)
      .catch((e) => ({ status: "error" as const, error: String(e) }));
    setDrafting(false);
    if (result.status === "error")
      toast.error(t("notes.followUp.failed"), {
        description: problemText(result.error, status, t).text,
      });
  };

  const toggle = async (id: number, next: boolean) => {
    setDone((d) => ({ ...d, [id]: next }));
    const result = await commands.setNoteActionDone(id, next).catch(() => null);
    if (result?.status !== "ok") setDone((d) => ({ ...d, [id]: !next }));
  };

  const actions = note.actions.map((a) => ({
    ...a,
    done: done[a.id] ?? a.done,
  }));
  const doneCount = actions.filter((a) => a.done).length;
  const people = peopleGroups(note, settings?.your_name);
  const topics = note.outline?.topics ?? [];
  /** A time that plays the recording from there, or shows its line. */
  const timeChip = (ms: number) => (
    <button
      type="button"
      onClick={() => (onPlay ? onPlay(ms) : onTime(ms))}
      title={t(onPlay ? "notes.summary.playFrom" : "notes.ask.jump", {
        time: clock(ms),
      })}
      className="ms-1.5 inline-flex items-center gap-1 rounded-[var(--r-xs)] bg-teal-50 px-1 align-[1px] text-[12.5px] font-medium tabular-nums text-teal-700 hover:bg-teal-100"
    >
      {onPlay && <Play className="h-2.5 w-2.5" aria-hidden="true" />}
      {clock(ms)}
    </button>
  );
  // A screenshot goes under the last topic that began before it was
  // taken. Ones from before the first timed topic, or in a summary whose
  // topics have no times, are listed on their own.
  const shots = note.shots ?? [];
  const topicShots: NoteShot[][] = topics.map(() => []);
  const looseShots: NoteShot[] = [];
  for (const shot of shots) {
    let owner = -1;
    topics.forEach((topic, i) => {
      if (
        topic.at_ms != null &&
        topic.at_ms <= shot.at_ms &&
        (owner < 0 || topic.at_ms >= (topics[owner].at_ms ?? 0))
      )
        owner = i;
    });
    if (owner >= 0) topicShots[owner].push(shot);
    else looseShots.push(shot);
  }
  const shotStrip = (list: NoteShot[]) =>
    dir &&
    list.length > 0 && (
      <div className="mt-2 flex flex-wrap gap-2">
        {list.map((shot) => (
          <ShotThumb
            key={shot.id}
            shot={shot}
            dir={dir}
            onOpen={() => setOpenShot(shot.id)}
            className="w-[176px]"
          />
        ))}
      </div>
    );
  const details = note.outline?.details ?? [];
  const sections = (note.outline?.sections ?? []).filter(
    (s) => s.points.length > 0,
  );
  const kind = note.outline?.kind;
  const canAsk = enabled && hasAi && note.lines > 0;
  // Lines were corrected after the summary was written.
  const stale =
    hasSummary &&
    !!note.edited_at &&
    !!note.summary_at &&
    note.edited_at > note.summary_at;

  if (transcribing)
    return (
      <p className="flex items-center gap-2 text-sm text-text-3">
        <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
        {t("notes.summary.transcribing")}
      </p>
    );

  return (
    <div>
      {summarising ? (
        <p
          role="status"
          className="flex items-center gap-2 text-sm text-text-2"
        >
          <Loader2
            className="h-4 w-4 animate-spin text-teal-700"
            aria-hidden="true"
          />
          {rewritingIn
            ? t("notes.summary.writingIn", {
                language: t(`notes.summary.languages.${rewritingIn}`),
              })
            : t("notes.summary.writing")}
        </p>
      ) : hasSummary ? (
        <>
          {stale && enabled && hasAi && (
            <p
              role="status"
              className="mb-4 flex flex-wrap items-center gap-x-2 gap-y-1 rounded-[var(--r-md)] bg-surface-2 px-3 py-2 text-[13px] text-text-2"
            >
              {note.summary_due
                ? t("notes.summary.due")
                : t("notes.summary.stale")}
              <button
                type="button"
                onClick={regenerate}
                className="font-medium text-teal-700 underline-offset-2 hover:underline"
              >
                {note.summary_due
                  ? t("notes.summary.updateNow")
                  : t("notes.summary.update")}
              </button>
            </p>
          )}
          <div className="mb-3 flex flex-wrap items-center gap-2">
            {kind && (KINDS as readonly string[]).includes(kind) && (
              <KindPicker
                kind={kind}
                disabled={!enabled || !hasAi || summarising}
                onPick={rewriteAs}
              />
            )}
            <LanguagePicker
              language={note.summary_language ?? null}
              disabled={!enabled || !hasAi || summarising}
              onPick={rewriteIn}
            />
          </div>
          {(people.attended.length > 0 ||
            people.invited.length > 0 ||
            people.mentioned.length > 0) && (
            <div className="mb-3 flex items-start gap-2 text-[13px] text-text-2">
              <Users
                className="mt-0.5 h-3.5 w-3.5 flex-none text-text-3"
                aria-label={t("notes.summary.people")}
              />
              <dl className="grid min-w-0 grid-cols-[auto_1fr] gap-x-2 gap-y-0.5">
                {(["attended", "invited", "mentioned"] as const).map(
                  (group) =>
                    people[group].length > 0 && (
                      <React.Fragment key={group}>
                        <dt className="text-text-3">
                          {t(`notes.summary.peopleGroup.${group}`)}
                        </dt>
                        <dd className="select-text">
                          {people[group].join(", ")}
                        </dd>
                      </React.Fragment>
                    ),
                )}
              </dl>
            </div>
          )}
          <p className="select-text text-[15px] leading-relaxed">
            {note.summary}
          </p>
          {topics.length > 0 && (
            <div className="mt-4 grid select-text gap-3">
              {topics.map((topic, i) => (
                <div key={i}>
                  <h4 className="text-sm font-medium">
                    {topic.heading}
                    {topic.at_ms != null && timeChip(topic.at_ms)}
                  </h4>
                  <p className="mt-0.5 text-sm leading-relaxed text-text-2">
                    {topic.text}
                  </p>
                  {shotStrip(topicShots[i] ?? [])}
                </div>
              ))}
            </div>
          )}
          {looseShots.length > 0 && (
            <section className="mt-6">
              <h3 className="mb-2 text-sm font-medium">
                {t("notes.shots.heading")}
              </h3>
              {shotStrip(looseShots)}
            </section>
          )}
          {dir && (
            <ShotViewer
              shots={shots}
              open={openShot}
              setOpen={setOpenShot}
              dir={dir}
              onPlay={onPlay}
            />
          )}
          {sections.map((section, i) => (
            <section key={i} className="mt-6">
              <h3 className="mb-2 text-sm font-medium">{section.heading}</h3>
              <ul className="grid select-text gap-1.5 ps-1 text-sm">
                {section.points.map((point, j) => (
                  <li key={j} className="flex gap-2.5">
                    <span
                      aria-hidden="true"
                      className="mt-[9px] h-1 w-1 flex-none rounded-full bg-text-3"
                    />
                    <Titled text={point} />
                  </li>
                ))}
              </ul>
            </section>
          ))}
          {note.decisions.length > 0 && (
            <section className="mt-6">
              <h3 className="mb-2 text-sm font-medium">
                {t("notes.summary.decisions")}
              </h3>
              <ul className="grid select-text gap-1.5 ps-1 text-sm">
                {note.decisions.map((d, i) => (
                  <li key={i} className="flex gap-2.5">
                    <span
                      aria-hidden="true"
                      className="mt-[9px] h-1 w-1 flex-none rounded-full bg-text-3"
                    />
                    <Titled text={d} />
                  </li>
                ))}
              </ul>
            </section>
          )}
          {actions.length > 0 && (
            <section className="mt-6">
              <h3 className="mb-1.5 flex items-baseline gap-2 text-sm font-medium">
                {t("notes.summary.actions")}
                <span className="text-xs font-normal tabular-nums text-text-3">
                  {t("notes.summary.doneCount", {
                    done: doneCount,
                    count: actions.length,
                  })}
                </span>
              </h3>
              <ul>
                {actions.map((a) => (
                  <li key={a.id}>
                    <label className="flex min-h-10 items-center gap-3 border-b border-line py-2 text-sm last:border-b-0">
                      <input
                        type="checkbox"
                        className="check"
                        checked={a.done}
                        onChange={(e) => toggle(a.id, e.target.checked)}
                      />
                      <span
                        className={`min-w-0 flex-1 ${a.done ? "text-text-3 line-through" : ""}`}
                      >
                        {a.done ? a.text : <Titled text={a.text} />}
                      </span>
                      <span
                        className={`flex-none rounded-[var(--r-xs)] px-1.5 py-0.5 text-xs ${
                          a.owner.toLowerCase() === "you"
                            ? "bg-teal-50 text-teal-700"
                            : "bg-surface-2 text-text-2"
                        }`}
                      >
                        {a.owner.toLowerCase() === "you"
                          ? t("notes.who.you")
                          : a.owner}
                      </span>
                    </label>
                  </li>
                ))}
              </ul>
            </section>
          )}
          {details.length > 0 && (
            <section className="mt-6">
              <h3 className="mb-2 text-sm font-medium">
                {t("notes.summary.details")}
              </h3>
              <div className="grid gap-3">
                {details.map((d, i) => (
                  <p
                    key={i}
                    className="select-text text-sm leading-relaxed text-text-2"
                  >
                    <span className="font-medium text-text">{d.heading}</span>
                    {d.heading ? ": " : ""}
                    {d.text}
                    {d.at_ms != null && timeChip(d.at_ms)}
                  </p>
                ))}
              </div>
            </section>
          )}
        </>
      ) : (
        <p className="text-sm text-text-2">
          {!issue
            ? t("notes.summary.noneYet")
            : note.summary_error &&
                !["short", "off", "none"].includes(code ?? "")
              ? t("notes.summary.failedWith", { problem: issue.text })
              : issue.text}{" "}
          {note.lines > 0 && !(issue?.fix && needsSetup) && (
            <button
              type="button"
              onClick={onShowTranscript}
              className="font-medium text-teal-700 underline-offset-2 hover:underline"
            >
              {t("notes.summary.readTranscript")}
            </button>
          )}
        </p>
      )}

      {!summarising && hasSummary && issue && note.summary_error && (
        <p className="mt-4 text-[13px] text-danger">
          {t("notes.summary.lastFailed", { problem: issue.text })}
        </p>
      )}

      {(hasSummary || issue?.fix || note.lines > 0) && (
        <div className="mt-5 flex flex-wrap items-center gap-2 border-t border-line pt-4">
          {hasSummary && (
            <Button variant="secondary" size="sm" onClick={onCopy}>
              <Copy className="h-3.5 w-3.5" aria-hidden="true" />
              {t("notes.summary.copy")}
            </Button>
          )}
          {hasSummary && (
            <Button variant="secondary" size="sm" onClick={onCopyFormatted}>
              <FileText className="h-3.5 w-3.5" aria-hidden="true" />
              {t("notes.summary.copyDocs")}
            </Button>
          )}
          {canSummarise && (
            <Button
              variant="secondary"
              size="sm"
              disabled={summarising}
              onClick={regenerate}
            >
              <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
              {hasSummary
                ? t("notes.summary.regenerate")
                : t("notes.summary.summarise")}
            </Button>
          )}
          {issue?.fix && needsSetup && (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => go("settings", "ai")}
            >
              {t("notes.summary.openAi")}
            </Button>
          )}
          {hasSummary && enabled && hasAi && (
            <Button
              variant="secondary"
              size="sm"
              disabled={drafting}
              onClick={draft}
            >
              {drafting ? (
                <Loader2
                  className="h-3.5 w-3.5 animate-spin motion-reduce:animate-none"
                  aria-hidden="true"
                />
              ) : (
                <Mail className="h-3.5 w-3.5" aria-hidden="true" />
              )}
              {drafting
                ? t("notes.followUp.drafting")
                : t("notes.followUp.draft")}
            </Button>
          )}
          {hasSummary && note.summary_model && (
            <span className="ms-1 text-xs text-text-3">
              {t("notes.summary.model", { model: note.summary_model })}
            </span>
          )}
        </div>
      )}

      {note.lines > 0 && <Ask note={note} ready={canAsk} onTime={onTime} />}
    </div>
  );
};
