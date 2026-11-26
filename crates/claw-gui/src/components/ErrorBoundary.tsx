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
          className="w-full max-w-lg border border-danger-500/40 bg-surface-secondary"
        >
          <div className="flex items-center gap-2 border-b border-border-primary px-4 py-3">
            <AlertTriangle className="h-4 w-4 shrink-0 text-danger-500" aria-hidden="true" />
            <h1 className="min-w-0 text-sm font-semibold">{this.props.t("panel.workspaceFailed")}</h1>
          </div>
          <div className="px-4 py-4">
            <p className="text-sm text-text-secondary">
              {this.props.t("panel.workspaceFailedDescription")}
            </p>
            <p className="mt-3 break-words border border-border-primary bg-surface-inset px-3 py-2 font-mono text-xs leading-5 text-danger-500">
              {this.state.message || this.props.t("panel.unknownUiError")}
            </p>
            <div className="mt-4 flex justify-end">
              <button
                type="button"
                onClick={this.retry}
                className="ui-btn ui-btn-secondary min-h-11"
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
