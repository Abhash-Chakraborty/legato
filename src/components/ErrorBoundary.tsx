import { Component, useState, type ErrorInfo, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "./ui/Button";

interface ErrorBoundaryProps {
  children: ReactNode;
  context: string;
  /** "panel" says the part failed and offers Try again; "hidden" drops it. */
  fallback?: "panel" | "hidden";
}

interface ErrorBoundaryState {
  error: Error | null;
}

/** Keeps a failing part of the window from blanking the rest of it. */
export class ErrorBoundary extends Component<
  ErrorBoundaryProps,
  ErrorBoundaryState
> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error(
      `Error rendering ${this.props.context}:`,
      error,
      info.componentStack,
    );
  }

  private retry = () => this.setState({ error: null });

  render(): ReactNode {
    const { error } = this.state;
    if (!error) return this.props.children;
    if (this.props.fallback === "hidden") return null;
    return <FailedPanel error={error} onRetry={this.retry} />;
  }
}

function FailedPanel({
  error,
  onRetry,
}: {
  error: Error;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const details = `${error.name}: ${error.message}`;
  const copy = () => {
    navigator.clipboard.writeText(details).then(
      () => setCopied(true),
      () => setCopied(false),
    );
  };
  return (
    <div
      role="alert"
      className="mx-auto mt-16 flex max-w-[420px] flex-col items-start gap-3"
    >
      <h2 className="text-[17px] font-semibold text-text">
        {t("errors.page.title")}
      </h2>
      <p className="text-[14px] text-text-2">{t("errors.page.body")}</p>
      <div className="flex gap-2">
        <Button onClick={onRetry}>{t("errors.page.retry")}</Button>
        <Button variant="secondary" onClick={copy}>
          {copied ? t("errors.page.copied") : t("errors.page.copy")}
        </Button>
      </div>
    </div>
  );
}
