;;; jcode-emacs-test-restore-layout.el --- window layout restore ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #27: jcode-emacs-restore-layout rebuilds transcript above
;; input below with configured height, restores an enabled side window
;; unless hidden, works from any buffer, is bound to C-c j L, signals a
;; user-error without a session, and leaves windows untouched in batch.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-restore-layout--cleanup-side-buffers ()
  "Kill side-window content buffers if present."
  (dolist (name (list jcode-emacs-panels-side-panel-buffer-name
                      jcode-emacs-panels-todos-buffer-name
                      "*Treemacs*"))
    (let ((buf (get-buffer name)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(defun jcode-emacs-test-restore-layout--mess-up (chat)
  "Create a messy layout with extra splits, not showing input.
CHAT is used in one of the extra windows."
  (delete-other-windows)
  (set-window-buffer (selected-window) chat)
  (split-window-right)
  (split-window-below)
  (other-window -1))

(ert-deftest jcode-emacs-test-restore-layout-messy-layout ()
  "Restore from a messy layout gives transcript above input, input selected."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-restore-messy"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (other (generate-new-buffer " *jcode-restore-other*"))
         (config (current-window-configuration))
         (jcode-emacs-input-window-height 0.25))
    (unwind-protect
        (let ((noninteractive nil))
          (setf (jcode-emacs--session-side-window-hidden session) t)
          (jcode-emacs-test-restore-layout--mess-up chat)
          (set-window-buffer (selected-window) other)
          (set-buffer other)
          (should (> (length (window-list)) 2))
          (should-not (get-buffer-window input))
          (should (eq (jcode-emacs-restore-layout) input))
          (let ((cw (get-buffer-window chat))
                (iw (get-buffer-window input)))
            (should cw)
            (should iw)
            (should-not (eq cw iw))
            (should (= (length (window-list)) 2))
            ;; Transcript window is above the input window.
            (should (< (nth 1 (window-edges cw)) (nth 1 (window-edges iw))))
            (should (eq (selected-window) iw))
            (should (eq (window-buffer (selected-window)) input))
            (with-current-buffer input
              (should (= (point) (point-max))))
            (should (= (window-point iw) (point-max)))))
      (set-window-configuration config)
      (when (buffer-live-p other) (kill-buffer other))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-restore-layout-keybinding ()
  "C-c j L resolves to jcode-emacs-restore-layout."
  (should (eq (lookup-key jcode-emacs-command-map (kbd "L"))
              'jcode-emacs-restore-layout))
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-restore-key"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session)))
    (unwind-protect
        (with-current-buffer chat
          (should (eq (key-binding (kbd "C-c j L"))
                      'jcode-emacs-restore-layout)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-restore-layout-no-session ()
  "Without a current session restore-layout signals user-error and changes nothing."
  (let ((jcode-emacs--sessions (make-hash-table :test 'equal))
        (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (split-window-right)
          (let ((windows-before (length (window-list))))
            (let ((err (should-error (jcode-emacs-restore-layout)
                                     :type 'user-error)))
              (should (string-match-p "M-x jcode-emacs"
                                      (error-message-string err))))
            (should (= (length (window-list)) windows-before))
            (should-not (jcode-emacs-session-list))))
      (set-window-configuration config))))

(ert-deftest jcode-emacs-test-restore-layout-height-follows-setting ()
  "Restored input height follows jcode-emacs-input-window-height."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-restore-height"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (setf (jcode-emacs--session-side-window-hidden session) t)
          (let ((jcode-emacs-input-window-height 0.3))
            (jcode-emacs-test-restore-layout--mess-up chat)
            (jcode-emacs-restore-layout session)
            (let* ((iw (get-buffer-window
                        (jcode-emacs--session-input-buffer session)))
                   (cw (get-buffer-window chat))
                   (total (+ (window-total-height iw)
                             (window-total-height cw))))
              (should (= (window-total-height iw)
                         (jcode-emacs-input-window--target-height total)))))
          (let ((jcode-emacs-input-window-height 7))
            (jcode-emacs-test-restore-layout--mess-up chat)
            (jcode-emacs-restore-layout session)
            (let ((iw (get-buffer-window
                       (jcode-emacs--session-input-buffer session))))
              (should (= (window-total-height iw) 7)))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-restore-layout-side-window ()
  "Restores an enabled side window unless the session hid it."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-restore-side"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (jcode-emacs-side-window-width 30)
         (jcode-emacs-side-window-side 'right)
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          ;; Enabled and not hidden: side window is restored alongside.
          (setf (jcode-emacs--session-side-window-source session) 'side-panel
                (jcode-emacs--session-side-window-hidden session) nil)
          (jcode-emacs-test-restore-layout--mess-up chat)
          (jcode-emacs-restore-layout session)
          (let ((sw (jcode-emacs-side-window--window)))
            (should (window-live-p sw))
            (should (eq (window-parameter sw 'window-side) 'right))
            (should (equal (buffer-name (window-buffer sw))
                           jcode-emacs-panels-side-panel-buffer-name))
            (should (= (window-total-width sw) 30)))
          (should (eq (window-buffer (selected-window)) input))
          ;; Hidden: restore-layout must not reopen the side window.
          (when (jcode-emacs-side-window--window)
            (delete-window (jcode-emacs-side-window--window)))
          (setf (jcode-emacs--session-side-window-hidden session) t)
          (jcode-emacs-test-restore-layout--mess-up chat)
          (jcode-emacs-restore-layout session)
          (should-not (jcode-emacs-side-window--window))
          (should (= (length (window-list)) 2))
          (should (eq (window-buffer (selected-window)) input)))
      (set-window-configuration config)
      (jcode-emacs-test-restore-layout--cleanup-side-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-restore-layout-batch-unchanged ()
  "Noninteractive restore-layout returns input without touching windows."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-restore-batch"))
         (session (jcode-emacs-test--ctx-session ctx))
         (input (jcode-emacs--session-input-buffer session))
         (before (window-list)))
    (unwind-protect
        (let ((noninteractive t))
          (should (eq (jcode-emacs-restore-layout session) input))
          (should (equal (window-list) before)))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-restore-layout)

;;; jcode-emacs-test-restore-layout.el ends here
