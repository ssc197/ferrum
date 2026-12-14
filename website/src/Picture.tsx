import type { Shot } from './content';

const IMG = `${import.meta.env.BASE_URL}img/`;

// AVIF, then WebP at two widths, then the original PNG.
export default function Picture({ shot, eager = false, sizes }: { shot: Shot; eager?: boolean; sizes: string }) {
  return (
    <picture>
      <source
        type="image/avif"
        srcSet={`${IMG}${shot.file}-800.avif 800w, ${IMG}${shot.file}-1600.avif 1600w`}
        sizes={sizes}
      />
      <source
        type="image/webp"
        srcSet={`${IMG}${shot.file}-800.webp 800w, ${IMG}${shot.file}-1600.webp 1600w`}
        sizes={sizes}
      />
      <img
        src={`${IMG}${shot.file}.png`}
        alt={shot.alt}
        width={shot.w}
        height={shot.h}
        loading={eager ? 'eager' : 'lazy'}
        decoding="async"
        fetchPriority={eager ? 'high' : 'auto'}
      />
    </picture>
  );
}
