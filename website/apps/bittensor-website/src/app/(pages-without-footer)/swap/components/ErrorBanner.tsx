'use client';

import type {AppError, ErrorAction} from '../rails/errors';
import styles from '../page.module.css';

export function ErrorBanner({
  error,
  onAction,
  onDismiss,
}: {
  error: AppError;
  onAction: (action: ErrorAction) => void;
  onDismiss: () => void;
}) {
  return (
    <div className={styles.errorBanner} role='alert'>
      <div>
        <p className={styles.errorTitle}>{error.title}</p>
        <p className={styles.note}>{error.detail}</p>
        <p className={styles.supportId}>
          Support id:{' '}
          <button
            type='button'
            className={styles.copyId}
            onClick={() => navigator.clipboard?.writeText(error.supportId)}
          >
            {error.supportId}
          </button>
        </p>
      </div>
      <div className={styles.errorActions}>
        {error.action && (
          <button
            type='button'
            className={styles.primary}
            onClick={() => onAction(error.action!)}
          >
            {error.action.label}
          </button>
        )}
        <button type='button' className={styles.ghost} onClick={onDismiss}>
          Dismiss
        </button>
      </div>
    </div>
  );
}
