import React from "react";
import { useTranslation } from "react-i18next";
import { ArrowDownRight, ArrowUpRight } from "@/icons";
import type { InsightsRange, MeetingInsights, MeetingWeek } from "@/bindings";
import { useSettings } from "../../../hooks/useSettings";
import { useNavStore } from "../../../stores/navStore";
import { Button } from "../../ui/Button";
import { durationLabel } from "../../notes/notes";
import { change, labelledWeek, parseDay, topicTotals } from "./insights";
import { Card, Figure, ShareBar, TimeFigure } from "./parts";

interface TabProps {
  data: MeetingInsights;
  range: InsightsRange;
}

/** A topic's colour: the page's accent, fading toward the card for each
 *  topic after the first, but never so far that it's lost on a dark card.
 *  Other is grey, and without topics every bar is the plain bar colour. */
const TOPIC_MIX = [100, 74, 52, 36];
const topicColor = (i: number, topics: number): string =>
  topics === 0
    ? "var(--teal-300)"
    : i < TOPIC_MIX.length
      ? `color-mix(in oklab, var(--teal-700) ${TOPIC_MIX[i]}%, var(--surface))`
      : "var(--text-4)";

/** The change against the same span before, as the Words card shows it. */
const Change: React.FC<{
  now: number;
  before: number | undefined;
  range: InsightsRange;
}> = ({ now, before, range }) => {
  const { t } = useTranslation();
  const delta = before === undefined ? null : change(now, before);
  if (delta === null) return null;
  return (
    <p className="mt-1 inline-flex items-center gap-1 text-[13px] text-text-2">
      {delta >= 0 ? (
        <ArrowUpRight className="h-3.5 w-3.5" aria-hidden="true" />
      ) : (
        <ArrowDownRight className="h-3.5 w-3.5" aria-hidden="true" />
      )}
      {t(`insights.words.vs.${range}`, {
        change: `${delta >= 0 ? "+" : "−"}${Math.abs(delta)}%`,
      })}
    </p>
  );
};

const TotalsCard: React.FC<TabProps> = ({ data, range }) => {
  const { t, i18n } = useTranslation();
  const { current, previous } = data;
  return (
    <Card title={t("insights.meetings.title")}>
      <div className="mb-4 grid grid-cols-2 gap-4">
        <div className="flex flex-col">
          <TimeFigure ms={current.ms} locale={i18n.language} />
          <p className="mt-2 text-[13px] text-text-2">
            {t("insights.meetings.time")}
          </p>
          <Change now={current.ms} before={previous?.ms} range={range} />
        </div>
        <div className="flex flex-col">
          <Figure value={current.meetings} locale={i18n.language} />
          <p className="mt-2 text-[13px] text-text-2">
            {t("insights.meetings.count", { count: current.meetings })}
          </p>
          <Change
            now={current.meetings}
            before={previous?.meetings}
            range={range}
          />
        </div>
      </div>
      <p className="mt-auto border-t border-line pt-3 text-[13px] text-text-2">
        {t("insights.meetings.allTime", { count: data.all_meetings })}
      </p>
    </Card>
  );
};

const useWeekText = (data: MeetingInsights) => {
  const { t, i18n } = useTranslation();
  const names = [...data.topics, t("insights.meetings.chart.other")];
  const day = (start: string) =>
    parseDay(start).toLocaleDateString(i18n.language, {
      month: "short",
      day: "numeric",
    });
  const label = (w: MeetingWeek) => {
    if (!w.meetings)
      return t("insights.meetings.chart.weekNone", { day: day(w.start) });
    const week = t("insights.meetings.chart.weekBar", {
      day: day(w.start),
      time: durationLabel(w.ms),
      count: w.meetings,
    });
    if (data.topics.length === 0) return week;
    const topics = w.topics
      .map((ms, i) =>
        ms > 0
          ? t("insights.meetings.chart.topicTime", {
              topic: names[i],
              time: durationLabel(ms),
            })
          : null,
      )
      .filter(Boolean)
      .join(", ");
    return t("insights.meetings.chart.weekTopics", { week, topics });
  };
  return { names, day, label };
};

const ChartCard: React.FC<TabProps & { className?: string }> = ({
  data,
  className,
}) => {
  const { t } = useTranslation();
  const { names, day, label } = useWeekText(data);
  const weeks = data.weeks;
  const max = Math.max(1, ...weeks.map((w) => w.ms));
  const totals = topicTotals(weeks, data.topics.length);
  const gap = weeks.length > 12 ? "gap-[3px]" : "gap-3";
  const title = t("insights.meetings.chart.title");

  return (
    <Card
      title={title}
      className={className}
      aside={
        <span className="text-[13px] text-text-3">
          {t("insights.meetings.chart.window", { count: weeks.length })}
        </span>
      }
    >
      <div
        role="group"
        aria-label={title}
        className={`mt-auto flex h-36 items-end ${gap}`}
      >
        {weeks.map((w, i) => (
          <div
            key={w.start}
            role="img"
            aria-label={label(w)}
            title={label(w)}
            className="grow-y flex min-w-0 flex-1 flex-col-reverse gap-px overflow-hidden rounded-t-[3px]"
            style={
              {
                height: `${w.ms ? Math.max(4, (w.ms / max) * 100) : 2}%`,
                "--i": i,
              } as React.CSSProperties
            }
          >
            {w.ms === 0 ? (
              <span className="block h-full w-full bg-surface-3" />
            ) : (
              w.topics.map((ms, ti) =>
                ms > 0 ? (
                  <span
                    key={ti}
                    className="block w-full flex-none"
                    style={{
                      height: `${(ms / w.ms) * 100}%`,
                      background: topicColor(ti, data.topics.length),
                    }}
                  />
                ) : null,
              )
            )}
          </div>
        ))}
      </div>
      <div
        aria-hidden="true"
        className={`mt-1.5 flex ${gap} text-[11px] text-text-3`}
      >
        {weeks.map((w, i) => (
          <span
            key={w.start}
            className="flex min-w-0 flex-1 justify-center whitespace-nowrap"
          >
            {labelledWeek(i, weeks.length) ? day(w.start) : ""}
          </span>
        ))}
      </div>
      {data.topics.length > 0 && (
        <div
          aria-hidden="true"
          className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-text-3"
        >
          {names.map((name, i) =>
            totals[i] > 0 ? (
              <span key={name} className="inline-flex items-center gap-1.5">
                <span
                  className="h-2.5 w-2.5 rounded-[2px]"
                  style={{ background: topicColor(i, data.topics.length) }}
                />
                {name}
              </span>
            ) : null,
          )}
        </div>
      )}
    </Card>
  );
};

/** A row of a list card: a name, its share as a bar, and two figures. */
const rowClass =
  "-mx-2 flex h-9 w-[calc(100%+16px)] items-center gap-3 rounded-[var(--r-sm)] px-2 text-start text-sm";

const TopicsCard: React.FC<TabProps> = ({ data }) => {
  const { t } = useTranslation();
  const go = useNavStore((s) => s.go);
  const goTo = useNavStore((s) => s.goTo);
  const { names } = useWeekText(data);
  const totals = topicTotals(data.weeks, data.topics.length);
  const all = Math.max(
    1,
    totals.reduce((a, b) => a + b, 0),
  );
  const content = (i: number) => (
    <>
      <span className="flex min-w-0 flex-[1.2] items-center gap-2.5">
        <span
          aria-hidden="true"
          className="h-2.5 w-2.5 flex-none rounded-[2px]"
          style={{ background: topicColor(i, data.topics.length) }}
        />
        <span className="truncate">{names[i]}</span>
      </span>
      <span className="hidden flex-1 min-[520px]:block">
        <ShareBar share={totals[i] / all} index={i} />
      </span>
      <span className="w-[92px] flex-none text-end tabular-nums text-text-2">
        {durationLabel(totals[i])}
      </span>
    </>
  );

  return (
    <Card
      title={t("insights.meetings.topics.title")}
      aside={
        <span className="text-[13px] text-text-3">
          {t("insights.meetings.chart.window", { count: data.weeks.length })}
        </span>
      }
    >
      {data.topics.length === 0 ? (
        <div className="flex flex-1 flex-col items-start justify-center gap-3 py-4">
          <p className="text-[13px] text-text-2">
            {t("insights.meetings.topics.none")}
          </p>
          <Button variant="secondary" size="sm" onClick={() => go("notes")}>
            {t("insights.meetings.topics.openNotes")}
          </Button>
        </div>
      ) : (
        <>
          <ul className="flex flex-col">
            {data.topics.map((topic, i) => (
              <li key={topic}>
                <button
                  type="button"
                  onClick={() => goTo("notes", `tag:${topic}`)}
                  title={t("insights.meetings.topics.open", { topic })}
                  className={`${rowClass} transition-colors duration-[var(--dur-1)] hover:bg-surface-2 hover:duration-0`}
                >
                  {content(i)}
                </button>
              </li>
            ))}
            {totals[data.topics.length] > 0 && (
              <li className={rowClass}>{content(data.topics.length)}</li>
            )}
          </ul>
          <p className="mt-auto border-t border-line pt-3 text-xs text-text-3">
            {t("insights.meetings.topics.help")}
          </p>
        </>
      )}
    </Card>
  );
};

const PeopleCard: React.FC<TabProps> = ({ data, range }) => {
  const { t } = useTranslation();
  const go = useNavStore((s) => s.go);
  const { settings } = useSettings();
  const top = data.people[0]?.ms || 1;
  const named = (settings?.your_name ?? "").trim() !== "";

  return (
    <Card
      title={t("insights.meetings.people.title")}
      aside={
        <span className="text-[13px] text-text-3">
          {t(`insights.inRange.${range}`)}
        </span>
      }
    >
      {data.people.length === 0 ? (
        <p className="py-4 text-[13px] text-text-2">
          {t("insights.meetings.people.none")}
        </p>
      ) : (
        <ul className="flex flex-col">
          {data.people.map((p, i) => (
            <li key={p.name} className={rowClass}>
              <span className="min-w-0 flex-[1.2] truncate font-medium">
                {p.name}
              </span>
              <span className="hidden flex-1 min-[520px]:block">
                <ShareBar share={p.ms / top} index={i} />
              </span>
              <span className="w-24 flex-none text-end text-[13px] tabular-nums text-text-3">
                {t("insights.meetings.people.meetings", {
                  count: p.meetings,
                })}
              </span>
              <span className="w-[92px] flex-none text-end tabular-nums text-text-2">
                {durationLabel(p.ms)}
              </span>
            </li>
          ))}
        </ul>
      )}
      {!named && (
        <div className="mt-auto flex flex-wrap items-center justify-between gap-2 border-t border-line pt-3">
          <span className="text-[13px] text-text-2">
            {t("insights.meetings.people.noName")}
          </span>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => go("settings", "general")}
          >
            {t("insights.meetings.people.setName")}
          </Button>
        </div>
      )}
    </Card>
  );
};

/** Time in meetings, by topic, and the people you spend it with, from the
 *  meeting notes on this PC. */
export const MeetingsTab: React.FC<TabProps> = ({ data, range }) => {
  const { t } = useTranslation();
  const go = useNavStore((s) => s.go);
  if (data.current.meetings === 0)
    return (
      <div className="grid place-items-center gap-1.5 rounded-[var(--r-lg)] border border-line bg-surface px-6 py-16 text-center">
        <h2 className="text-[15px] font-medium">
          {t("insights.meetings.empty.title")}
        </h2>
        <p className="max-w-[420px] text-[13px] text-text-3">
          {t("insights.meetings.empty.body")}
        </p>
        <Button
          variant="secondary"
          size="sm"
          className="mt-2"
          onClick={() => go("notes")}
        >
          {t("insights.meetings.empty.open")}
        </Button>
      </div>
    );
  return (
    <div className="flex flex-col gap-4">
      <div className="grid grid-cols-1 gap-4 min-[960px]:grid-cols-3">
        <TotalsCard data={data} range={range} />
        <ChartCard
          data={data}
          range={range}
          className="min-[960px]:col-span-2"
        />
      </div>
      <div className="grid grid-cols-1 gap-4 min-[960px]:grid-cols-2">
        <PeopleCard data={data} range={range} />
        <TopicsCard data={data} range={range} />
      </div>
    </div>
  );
};
