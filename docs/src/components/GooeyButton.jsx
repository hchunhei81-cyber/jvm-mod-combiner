/**
 * High-contrast pill CTA with a connected 44x44 circular arrow badge
 * merged via an SVG gooey filter (feGaussianBlur + feColorMatrix).
 * Splits smoothly on hover with translateX(10px) + subtle arrow slide.
 */
export function GooeyFilterDefs() {
  return (
    <svg className="bp-goo-defs" aria-hidden="true" focusable="false">
      <defs>
        <filter id="bp-goo-filter">
          <feGaussianBlur in="SourceGraphic" stdDeviation="6" result="blur" />
          <feColorMatrix
            in="blur"
            mode="matrix"
            values="1 0 0 0 0  0 1 0 0 0  0 0 1 0 0  0 0 0 22 -9"
            result="goo"
          />
          <feComposite in="SourceGraphic" in2="goo" operator="atop" />
        </filter>
      </defs>
    </svg>
  );
}

function ArrowIcon() {
  return (
    <svg
      className="bp-goo-arrow"
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
    >
      <path
        d="M3.5 12.5L12.5 3.5M12.5 3.5H5.5M12.5 3.5V10.5"
        stroke="currentColor"
        strokeWidth="1.75"
        strokeLinecap="square"
      />
    </svg>
  );
}

export function GooeyButton({ href, onClick, id, label, target, rel }) {
  const content = (
    <span className="bp-goo-stage">
      <span className="bp-goo-pill">{label}</span>
      <span className="bp-goo-circle" aria-hidden="true">
        <ArrowIcon />
      </span>
    </span>
  );

  if (href) {
    return (
      <a
        href={href}
        id={id}
        className="bp-goo-cta"
        onClick={onClick}
        target={target}
        rel={rel}
      >
        {content}
      </a>
    );
  }

  return (
    <button type="button" id={id} className="bp-goo-cta" onClick={onClick}>
      {content}
    </button>
  );
}
