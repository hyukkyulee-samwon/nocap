export function LogoMark({ size = 24, className = '' }: { size?: number; className?: string }) {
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
