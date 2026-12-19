import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import "./styles.css";

interface ErrorBoundaryState {
  error: Error | null;
}

class AppErrorBoundary extends React.Component<
  { children: React.ReactNode },
  ErrorBoundaryState
> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  render() {
    if (this.state.error) {
      return (
        <div
          style={{
            padding: 28,
            color: "var(--text-0, #f4f4f5)",
            background: "var(--bg-canvas, #09090b)",
            minHeight: "100vh",
            fontFamily: "ui-monospace, monospace",
          }}
        >
          <h2 style={{ marginTop: 0, color: "var(--err, #f87171)" }}>Jarvis UI crashed</h2>
          <pre
            style={{
              whiteSpace: "pre-wrap",
              background: "var(--bg-surface, #141418)",
              padding: 16,
              borderRadius: 10,
              border: "1px solid var(--border-strong, rgba(255,255,255,0.14))",
            }}
          >
            {this.state.error.message}
            {"\n\n"}
            {this.state.error.stack}
          </pre>
          <button
            type="button"
            onClick={() => window.location.reload()}
            style={{
              marginTop: 12,
              padding: "8px 14px",
              borderRadius: 8,
              border: "1px solid var(--border-strong, rgba(255,255,255,0.2))",
              background: "var(--accent-strong, #6366f1)",
              color: "#fff",
              cursor: "pointer",
            }}
          >
            Reload Jarvis
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </React.StrictMode>
);
