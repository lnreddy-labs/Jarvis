import React from "react";
import type { ResolvedTheme, ThemePreference } from "../lib/theme";

interface ThemeToggleButtonProps {
  resolvedTheme: ResolvedTheme;
  themePreference?: ThemePreference;
  onToggle: () => void;
  className?: string;
  size?: number;
}

export const ThemeToggleButton: React.FC<ThemeToggleButtonProps> = ({
  resolvedTheme,
  themePreference,
  onToggle,
  className = "mc-icon-btn",
  size = 15,
}) => {
  const isDark = resolvedTheme === "dark";
  const modeHint = themePreference === "system" ? " (System)" : "";
  const label = isDark ? "Switch to light theme" : "Switch to dark theme";
  const title = `${label}${modeHint}`;

  return (
    <button
      type="button"
      className={className}
      title={title}
      aria-label={label}
      aria-pressed={!isDark}
      data-testid="theme-toggle-btn"
      onClick={onToggle}
    >
      {isDark ? (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <circle cx="12" cy="12" r="4" />
          <path d="M12 2v2" />
          <path d="M12 20v2" />
          <path d="m4.93 4.93 1.41 1.41" />
          <path d="m17.66 17.66 1.41 1.41" />
          <path d="M2 12h2" />
          <path d="M20 12h2" />
          <path d="m6.34 17.66-1.41 1.41" />
          <path d="m19.07 4.93-1.41 1.41" />
        </svg>
      ) : (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z" />
        </svg>
      )}
    </button>
  );
};
