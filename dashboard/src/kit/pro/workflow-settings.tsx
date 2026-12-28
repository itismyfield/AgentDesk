// Copyright (c) 2026 itismyfield. Clean-room implementation written from public preview specs (itismyfield/agentdesk-ui-kit@d8a98a95382dfeed2a9dc5ae97da88ddd7ca9379); holds no affectUI Pro source.
import { useLayoutEffect, useRef, type ReactNode } from 'react';
import { X } from 'lucide-react';
import type { WorkflowNode } from './workflow-canvas';

export function WorkflowSettings({ node, narrow, onClose, children }: {
  node: WorkflowNode; narrow: boolean; onClose: () => void; children: ReactNode;
}) {
  const box = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    if (narrow) box.current?.showModal?.();
  }, [narrow]);
  const panel = <>
    <header className="aui-workflow-builder-settings-head">
      <span className="aui-workflow-builder-tile" data-kind={node.kind} data-lg aria-hidden>{node.icon}</span>
      <span className="aui-workflow-builder-settings-title"><strong title={node.title}>{node.title}</strong><span>{node.tag}</span></span>
      <button type="button" className="aui-workflow-builder-icon" aria-label="설정 닫기" title="닫기 (Esc)" onClick={onClose}><X aria-hidden /></button>
    </header>
    <div className="aui-workflow-builder-settings-body">
      {node.error && <p role="alert">{node.error}</p>}
      {children}
    </div>
  </>;
  return narrow ? <dialog ref={box} className="aui-workflow-builder-settings" data-sheet aria-label="단계 설정"
    onCancel={onClose} onClick={e => { if (e.target === box.current) onClose(); }}>{panel}</dialog>
    : <aside className="aui-workflow-builder-settings" aria-label="단계 설정"
      onKeyDown={e => { if (e.key === 'Escape' && !e.defaultPrevented) onClose(); }}>{panel}</aside>;
}
