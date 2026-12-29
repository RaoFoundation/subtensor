'use client';

import {useEffect, useRef, type ReactNode} from 'react';
import styles from '../page.module.css';
import {Cross} from './icons';

const FOCUSABLE = 'button:not(:disabled), input:not(:disabled), a[href]';

/**
 * A list to choose from, over the page. Escape and a click beside it close it. The keyboard
 * stays inside it while it is open, and goes back to where it was when it closes.
 */
export function Dialog({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  // The effect below runs once: it reads the newest `onClose` from here.
  const close = useRef(onClose);
  close.current = onClose;

  useEffect(() => {
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const first = panel.current?.querySelector<HTMLElement>('input') ?? panel.current;
    first?.focus();

    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        close.current();
        return;
      }
      if (event.key !== 'Tab' || !panel.current) return;
      const stops = [...panel.current.querySelectorAll<HTMLElement>(FOCUSABLE)];
      if (stops.length === 0) return;
      const last = stops[stops.length - 1];
      const inside = panel.current.contains(document.activeElement);
      if (event.shiftKey && (!inside || document.activeElement === stops[0])) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (!inside || document.activeElement === last)) {
        event.preventDefault();
        stops[0].focus();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('keydown', onKey);
      opener?.focus();
    };
  }, []);

  return (
    <div className={styles.veil} onClick={onClose}>
      <div
        ref={panel}
        className={styles.dialog}
        role='dialog'
        aria-modal='true'
        aria-label={title}
        tabIndex={-1}
        onClick={(event) => event.stopPropagation()}
      >
        <div className={styles.dialogHead}>
          <span>{title}</span>
          <button type='button' className={styles.dialogClose} onClick={onClose} aria-label='Close'>
            <Cross />
          </button>
        </div>
        {children}
      </div>
    </div>
  );
}
