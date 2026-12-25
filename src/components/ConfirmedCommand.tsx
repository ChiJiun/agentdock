import { useEffect, useId, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import { refocus } from './TaskActions';

const style = (primary: boolean) => primary ? 'primary-button' : 'secondary-button';

/** A command that ends the task: the first click only shows what it does, a second button runs it. */
export function ConfirmedCommand({ label, body, confirm, primary = false, disabled, available = true, onConfirm }: {
  label: string;
  body: string;
  confirm: string;
  /** The next step. Otherwise neither button is primary: another one on screen is. */
  primary?: boolean;
  /** For now, for example while a command runs: an open confirm stays. */
  disabled: boolean;
  /** `false` also closes an open confirm. */
  available?: boolean;
  onConfirm: (button: HTMLElement) => void;
}): ReactElement {
  const tr = useT();
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const group = useRef<HTMLDivElement>(null);
  const labelId = useId();
  const bodyId = useId();
  // Never onto the button that runs the command.
  useEffect(() => { if (open) group.current?.focus(); }, [open]);
  /** The trigger cannot take the focus while it is disabled: the panel around it does then. */
  const close = (from: Element | null) => {
    setOpen(false);
    refocus(from instanceof HTMLElement ? from : null, () => trigger.current?.disabled ? trigger.current.closest<HTMLElement>('[tabindex="-1"]') : trigger.current);
  };
  useEffect(() => {
    if (!available) close(group.current?.contains(document.activeElement) ? document.activeElement : null);
  }, [available]);
  return <>
    <div className="composer-buttons">
      <button type="button" ref={trigger} className={style(primary && !open)} disabled={disabled || !available || open} onClick={() => setOpen(true)}>{label}</button>
    </div>
    {open && <div role="group" ref={group} tabIndex={-1} aria-labelledby={labelId} aria-describedby={bodyId} className="accept-confirm">
      <p id={labelId}><strong>{label}</strong></p>
      <p id={bodyId}>{body}</p>
      <div className="composer-buttons">
        <button type="button" className={style(primary)} disabled={disabled || !available} onKeyDown={e => { if (e.repeat) e.preventDefault(); }} onClick={e => { setOpen(false); onConfirm(e.currentTarget); }}>{confirm}</button>
        <button type="button" className="secondary-button" onClick={e => close(e.currentTarget)}>{tr('pr.confirm.back')}</button>
      </div>
    </div>}
  </>;
}
