'use client';

import Link from 'next/link';
import type { ReactNode } from 'react';
import { SiliconProvider, type SiliconLinkProps } from '@teamofsilicons/silicon-ui/provider';
import { ToastStack, ToastStackProvider } from '@teamofsilicons/silicon-ui/toast-stack';
import { AppShell } from './shell';
import { WorkspaceProvider } from './workspace';

function SiliconNextLink(props: SiliconLinkProps) {
  return <Link {...props} />;
}

export function Providers({ children }: { children: ReactNode }) {
  return <SiliconProvider link={SiliconNextLink}>
    <ToastStackProvider>
      <WorkspaceProvider>
        <AppShell>{children}</AppShell>
      </WorkspaceProvider>
      <ToastStack />
    </ToastStackProvider>
  </SiliconProvider>;
}
