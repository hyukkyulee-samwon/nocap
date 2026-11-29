interface Props {
  size?: number;
  className?: string;
}

/**
 * nocap brand mark: Teenage Engineering / Dieter Rams inspired Analog VU Meter
 * with the needle pushed past the orange redline ("no cap").
 */
export function LogoMark({ size = 24, className = '' }: Props) {
  return (
    <img
      src="/app-icon.png?v=1.2.4"
      width={size}
      height={size}
      alt=""
      aria-hidden="true"
      draggable={false}
      style={{ width: size, height: size }}
      className={`select-none object-contain ${className}`.trim()}
    />
  );
}
