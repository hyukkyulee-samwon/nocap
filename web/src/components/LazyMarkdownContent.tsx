import { lazy, Suspense, type ComponentProps } from 'react';

const MarkdownContent = lazy(() => import('./MarkdownContent'));

export function LazyMarkdownContent(props: ComponentProps<typeof MarkdownContent>) {
  return (
    <Suspense fallback={<div className="whitespace-pre-wrap">{props.text}</div>}>
      <MarkdownContent {...props} />
    </Suspense>
  );
}
