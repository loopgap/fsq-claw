import { AlertTriangle, RotateCcw } from "lucide-react";
import { Component, type ErrorInfo, type ReactNode } from "react";
import { useI18n, type TranslationKey } from "@/i18n";

interface ErrorBoundaryProps {
  children: ReactNode;
}

export function ErrorBoundary({ children }: ErrorBoundaryProps) {
  const { t } = useI18n();
  return <ErrorBoundaryImpl t={t}>{children}</ErrorBoundaryImpl>;
}

interface ErrorBoundaryState {
  hasError: boolean;
  message: string;
}

class ErrorBoundaryImpl extends Component<ErrorBoundaryProps & {
  t: (key: TranslationKey, values?: Record<string, string | number>) => string;
}, ErrorBoundaryState> {
  state: ErrorBoundaryState = { hasError: false, message: "" };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { hasError: true, message: error.message || "Unknown UI error" };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("GUI rendering failed", error, info.componentStack);
  }

  private retry = () => {
    this.setState({ hasError: false, message: "" });
  };

  render() {
    if (!this.state.hasError) return this.props.children;

    return (
      <main className="flex min-h-dvh items-center justify-center bg-surface-primary px-6 text-text-primary">
        <section
          role="alert"
          className="w-full max-w-lg rounded-xl border border-danger-500/40 bg-surface-secondary p-6 shadow-xl"
        >
          <div className="flex items-start gap-3">
            <AlertTriangle className="mt-0.5 h-5 w-5 shrink-0 text-danger-400" aria-hidden="true" />
            <div className="min-w-0">
              <h1 className="text-base font-semibold">{this.props.t("panel.workspaceFailed")}</h1>
              <p className="mt-2 text-sm text-text-secondary">
                {this.props.t("panel.workspaceFailedDescription")}
              </p>
              <p className="mt-3 break-words rounded-md bg-surface-primary p-3 font-mono text-xs text-danger-300">
                {this.state.message || this.props.t("panel.unknownUiError")}
              </p>
              <button
                type="button"
                onClick={this.retry}
                className="mt-5 inline-flex min-h-11 items-center gap-2 rounded-lg border border-border-primary px-3 text-sm text-text-primary hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
              >
                <RotateCcw className="h-4 w-4" aria-hidden="true" />
                {this.props.t("panel.retry")}
              </button>
            </div>
          </div>
        </section>
      </main>
    );
  }
}
