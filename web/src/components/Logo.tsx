import { useId } from 'react';

interface Props {
  size?: number;
  className?: string;
}

/**
 * nocap brand mark: obsidian glass squircle featuring a sleek minimalist baseball cap
 * cleanly sliced by a luminous mint-emerald diagonal slash — literal visual wit for "no cap".
 */
export function LogoMark({ size = 24, className = '' }: Props) {
  const uid = useId().replace(/:/g, '');
  const bgId = `nc-bg-${uid}`;
  const auraId = `nc-aura-${uid}`;
  const rimId = `nc-rim-${uid}`;
  const capId = `nc-cap-${uid}`;
  const slashId = `nc-slash-${uid}`;
  const cutId = `nc-cut-${uid}`;

  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      aria-hidden="true"
      className={className}
    >
      <defs>
        <linearGradient id={bgId} x1="8" y1="2" x2="56" y2="62" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#23242B" />
          <stop offset="100%" stopColor="#09090B" />
        </linearGradient>
        <radialGradient id={auraId} cx="28%" cy="18%" r="72%">
          <stop offset="0%" stopColor="#34D399" stopOpacity="0.32" />
          <stop offset="55%" stopColor="#38BDF8" stopOpacity="0.09" />
          <stop offset="100%" stopColor="#09090B" stopOpacity="0" />
        </radialGradient>
        <linearGradient id={rimId} x1="32" y1="2" x2="32" y2="62" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#FFFFFF" stopOpacity="0.30" />
          <stop offset="50%" stopColor="#FFFFFF" stopOpacity="0.07" />
          <stop offset="100%" stopColor="#FFFFFF" stopOpacity="0.02" />
        </linearGradient>
        <linearGradient id={capId} x1="14" y1="20" x2="44" y2="43" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#FFFFFF" />
          <stop offset="100%" stopColor="#E4E4E7" />
        </linearGradient>
        <linearGradient id={slashId} x1="15" y1="49" x2="49" y2="15" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#10B981" />
          <stop offset="52%" stopColor="#34D399" />
          <stop offset="100%" stopColor="#A7F3D0" />
        </linearGradient>
        <mask id={cutId}>
          <rect width="64" height="64" fill="white" />
          <path d="M14.5 49.5L49.5 14.5" stroke="black" strokeWidth="10.2" strokeLinecap="round" />
        </mask>
      </defs>

      <rect x="2" y="2" width="60" height="60" rx="15" fill={`url(#${bgId})`} />
      <rect x="2" y="2" width="60" height="60" rx="15" fill={`url(#${auraId})`} />
      <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" stroke={`url(#${rimId})`} strokeWidth="1" />

      <g mask={`url(#${cutId})`}>
        <path
          d="M11.5 39.2C11.5 27.6 18.8 20.5 29.5 20.5C38.6 20.5 42.6 26.2 43.2 33.4L52.8 35.4C54.6 35.8 55.1 38.0 53.6 39.2C50.7 41.4 45.2 42.2 38.8 41.8L16.2 41.8C13.6 41.8 11.5 40.9 11.5 39.2Z"
          fill={`url(#${capId})`}
        />
        <path
          d="M12.5 38.5C21.5 37.8 31.5 37.6 43.2 34.4"
          stroke="#09090B"
          strokeOpacity="0.22"
          strokeWidth="1.6"
          strokeLinecap="round"
        />
      </g>

      <path
        d="M15.5 48.5L48.5 15.5"
        stroke={`url(#${slashId})`}
        strokeWidth="5.2"
        strokeLinecap="round"
      />
    </svg>
  );
}
