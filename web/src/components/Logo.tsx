interface Props {
  size?: number;
  className?: string;
}

/**
 * nocap brand mark: three multi-account quota bars beneath a horizontal
 * rate-limit ceiling ("cap") cleanly breached by the #1 burn-priority pillar.
 */
export function LogoMark({ size = 22, className = '' }: Props) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      aria-hidden="true"
      className={className}
    >
      <rect
        x="2"
        y="2"
        width="60"
        height="60"
        rx="14.5"
        fill="var(--btn-primary-bg)"
      />
      {/* Split ceiling ("cap" broken open) */}
      <rect
        x="12.5"
        y="23"
        width="11"
        height="3"
        rx="1.5"
        fill="var(--btn-primary-ink)"
        fillOpacity="0.45"
      />
      <rect
        x="40.5"
        y="23"
        width="11"
        height="3"
        rx="1.5"
        fill="var(--btn-primary-ink)"
        fillOpacity="0.45"
      />
      {/* Left quota bar */}
      <rect
        x="14"
        y="30.5"
        width="8"
        height="18.5"
        rx="2.2"
        fill="var(--btn-primary-ink)"
        fillOpacity="0.78"
      />
      {/* Center uncapped pillar breaking through the ceiling */}
      <path
        d="M28 46.8V18.2C28 17.2 28.56 16.29 29.45 15.84L34.35 13.38C35.22 12.95 36 13.58 36 14.55V46.8C36 48.015 35.015 49 33.8 49H30.2C28.985 49 28 48.015 28 46.8Z"
        fill="var(--btn-primary-ink)"
      />
      {/* Right quota bar */}
      <rect
        x="42"
        y="35.5"
        width="8"
        height="13.5"
        rx="2.2"
        fill="var(--btn-primary-ink)"
        fillOpacity="0.52"
      />
    </svg>
  );
}
