import type { Metadata } from 'next';
import { DocsPage } from '@/components/ting/docs';
import { links } from '@/lib/endpoints';

export const metadata: Metadata = { title: 'Documentation' };

export default function Page() {
  return <DocsPage links={links()} />;
}
