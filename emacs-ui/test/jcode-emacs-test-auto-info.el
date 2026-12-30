;;; jcode-emacs-test-auto-info.el --- automatic info windows ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #28: automatic overview/memory/commits info windows on
;; interactive session open/switch, configurable list, non-focus-stealing
;; display, refresh/close stability, batch no-op, and restore-layout reuse.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-auto-info--cleanup-buffers ()
  "Kill the three info buffers if they exist."
  (dolist (name (list jcode-emacs-info-overview-buffer-name
                      jcode-emacs-info-memory-buffer-name
                      jcode-emacs-info-commits-buffer-name))
    (let ((buf (get-buffer name)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(defun jcode-emacs-test-auto-info--window-for (name)
  "Return a window showing buffer NAME, or nil."
  (let ((buf (get-buffer name)))
    (and (buffer-live-p buf) (get-buffer-window buf))))

(ert-deftest jcode-emacs-test-auto-info-default-overview-without-focus-steal ()
  "Opening a session interactively shows overview and keeps input focused."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-auto-ov"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows '(overview))
              (jcode-emacs-info--auto-opened-session nil))
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (should (jcode-emacs-test-auto-info--window-for
                   jcode-emacs-info-overview-buffer-name))
          (should (get-buffer-window chat))
          (should (get-buffer-window input))
          (should (eq (window-buffer (selected-window)) input)))
      (set-window-configuration config)
      (jcode-emacs-test-auto-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-auto-info-disabled-list ()
  "A nil jcode-emacs-auto-info-windows suppresses all automatic popups."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-auto-off"))
         (session (jcode-emacs-test--ctx-session ctx))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil)
              (jcode-emacs-info--auto-opened-session nil))
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (dolist (name (list jcode-emacs-info-overview-buffer-name
                              jcode-emacs-info-memory-buffer-name
                              jcode-emacs-info-commits-buffer-name))
            (should-not (jcode-emacs-test-auto-info--window-for name))))
      (set-window-configuration config)
      (jcode-emacs-test-auto-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-auto-info-multiple-windows ()
  "Configured overview and memory info buffers both appear in windows."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-auto-multi"))
         (session (jcode-emacs-test--ctx-session ctx))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows '(overview memory))
              (jcode-emacs-info--auto-opened-session nil))
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (should (jcode-emacs-test-auto-info--window-for
                   jcode-emacs-info-overview-buffer-name))
          (should (jcode-emacs-test-auto-info--window-for
                   jcode-emacs-info-memory-buffer-name))
          (should (eq (window-buffer (selected-window)) input)))
      (set-window-configuration config)
      (jcode-emacs-test-auto-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-auto-info-refresh-and-close-stability ()
  "Refreshes do not duplicate or steal focus; closed windows stay closed."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-auto-stable"))
         (session (jcode-emacs-test--ctx-session ctx))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows '(overview))
              (jcode-emacs-info--auto-opened-session nil))
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (let* ((ov-buf (get-buffer jcode-emacs-info-overview-buffer-name))
                 (initial-count (length (window-list))))
            (should (buffer-live-p ov-buf))
            (should (get-buffer-window ov-buf))
            (should (eq (window-buffer (selected-window)) input))
            ;; Header refresh and info refresh keep one window, input focus.
            (jcode-emacs-render-refresh-header session)
            (with-current-buffer ov-buf
              (jcode-emacs-info-refresh))
            (should (= (length (window-list)) initial-count))
            (should (= (cl-count-if
                        (lambda (win) (eq (window-buffer win) ov-buf))
                        (window-list))
                       1))
            (should (eq (window-buffer (selected-window)) input))
            ;; User closes the info window with q.
            (select-window (get-buffer-window ov-buf))
            (quit-window)
            (select-window (get-buffer-window input))
            (should-not (jcode-emacs-test-auto-info--window-for
                         jcode-emacs-info-overview-buffer-name))
            ;; Refreshes and a repeated show for the same session do not reopen.
            (jcode-emacs-render-refresh-header session)
            (when (buffer-live-p ov-buf)
              (with-current-buffer ov-buf
                (jcode-emacs-info-refresh)))
            (should-not (jcode-emacs-test-auto-info--window-for
                         jcode-emacs-info-overview-buffer-name))
            (jcode-emacs-sessions-show session)
            (should-not (jcode-emacs-test-auto-info--window-for
                         jcode-emacs-info-overview-buffer-name))
            (should (eq (window-buffer (selected-window)) input))))
      (set-window-configuration config)
      (jcode-emacs-test-auto-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-auto-info-batch-unchanged ()
  "Noninteractive sessions-show does not pop up info windows."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-auto-batch"))
         (session (jcode-emacs-test--ctx-session ctx))
         (before (window-list)))
    (unwind-protect
        (let ((noninteractive t)
              (jcode-emacs-auto-info-windows '(overview))
              (jcode-emacs-info--auto-opened-session nil))
          (jcode-emacs-sessions-show session)
          (should (equal (window-list) before))
          (should-not (jcode-emacs-test-auto-info--window-for
                       jcode-emacs-info-overview-buffer-name))
          (should-not (get-buffer jcode-emacs-info-overview-buffer-name)))
      (jcode-emacs-test-auto-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-auto-info-restore-layout-reuses-buffer ()
  "restore-layout redisplay existing auto info buffers without stealing focus."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-auto-restore"))
         (session (jcode-emacs-test--ctx-session ctx))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows '(overview))
              (jcode-emacs-info--auto-opened-session nil))
          (setf (jcode-emacs--session-side-window-hidden session) t)
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (let ((ov-buf (get-buffer jcode-emacs-info-overview-buffer-name)))
            (should (buffer-live-p ov-buf))
            (when (get-buffer-window ov-buf)
              (delete-window (get-buffer-window ov-buf)))
            (should-not (get-buffer-window ov-buf))
            (jcode-emacs-restore-layout session)
            (should (get-buffer-window ov-buf))
            (should (eq (window-buffer (selected-window)) input))))
      (set-window-configuration config)
      (jcode-emacs-test-auto-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-auto-info)

;;; jcode-emacs-test-auto-info.el ends here
