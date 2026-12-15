import { useEffect, useRef } from 'react';
import type { ProjectView } from '../ipc/projects';
import { AddProjectForm } from './AddProjectForm';

/** `AddProjectForm` in a modal; Escape closes only this dialog, not a settings page behind it. */
export function AddProjectDialog({ onAdded, onClose }: { onAdded: (view: ProjectView) => void; onClose: () => void }) {
  const dialog = useRef<HTMLElement>(null);
  useEffect(() => dialog.current?.focus(), []);
  return <div className="switcher-backdrop" data-add-project>
    <section
      ref={dialog}
      tabIndex={-1}
      className="switcher"
      role="dialog"
      aria-modal="true"
      aria-labelledby="add-project-title"
      onKeyDown={event => {
        if (event.key !== 'Escape' || event.nativeEvent.isComposing) return;
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
    >
      <AddProjectForm onAdded={onAdded} onCancel={onClose}/>
    </section>
  </div>;
}
