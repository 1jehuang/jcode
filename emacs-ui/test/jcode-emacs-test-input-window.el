;;; jcode-emacs-test-input-window.el --- input window height ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #11: configurable input window height (fraction or line
;; count), clamping to `window-min-height', tiny-frame fallback without
;; errors, and unchanged batch behavior.

;;; Code:

(require 'ert)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-input-window--layout (ctx)
  "Return (INPUT-WIN CHAT-WIN TOTAL) after showing CTX's session."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session)))
    (delete-other-windows)
    (jcode-emacs-sessions-show session)
    (let ((iw (get-buffer-window input))
          (cw (get-buffer-window chat)))
      (should iw)
      (should cw)
      (list iw cw (+ (window-total-height iw) (window-total-height cw))))))

(ert-deftest jcode-emacs-test-input-window-default-ratio ()
  "Default height gives a small input window and a transcript >= 70%."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-iw-default"))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil)
              (jcode-emacs-input-window-height 0.2))
          (let* ((layout (jcode-emacs-test-input-window--layout ctx))
                 (iw (nth 0 layout))
                 (cw (nth 1 layout))
                 (total (nth 2 layout)))
            (should (= (window-total-height iw)
                       (jcode-emacs-input-window--target-height total)))
            (should (<= 3 (window-total-height iw) 8))
            (should (>= (* 10 (window-total-height cw)) (* 7 total)))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-window-custom-values ()
  "Fraction and integer settings both change the input window height."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-iw-custom"))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          ;; Fraction: 30% of the available height.
          (let* ((jcode-emacs-input-window-height 0.3)
                 (layout (jcode-emacs-test-input-window--layout ctx))
                 (iw (nth 0 layout))
                 (total (nth 2 layout)))
            (should (= (window-total-height iw)
                       (jcode-emacs-input-window--target-height total)))
            (should (= (window-total-height iw) (round (* 0.3 total)))))
          ;; Integer line count.
          (let* ((jcode-emacs-input-window-height 7)
                 (layout (jcode-emacs-test-input-window--layout ctx))
                 (iw (nth 0 layout))
                 (cw (nth 1 layout)))
            (should (= (window-total-height iw) 7))
            (should (> (window-total-height cw) (window-total-height iw)))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-window-min-clamp ()
  "Too-small height is clamped to at least `window-min-height'."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-iw-min"))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil)
              (jcode-emacs-input-window-height 1))
          (let* ((layout (jcode-emacs-test-input-window--layout ctx))
                 (iw (nth 0 layout)))
            (should (>= (window-total-height iw) window-min-height))
            (should (= (window-total-height iw) window-min-height))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-window-tiny-frame-no-error ()
  "A tiny frame shows the session without signaling a split error."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-iw-tiny"))
         (frame (selected-frame))
         (orig-height (frame-height frame))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (condition-case err
              (progn
                (set-frame-height frame 8)
                (let* ((session (jcode-emacs-test--ctx-session ctx))
                       (input (jcode-emacs--session-input-buffer session)))
                  (delete-other-windows)
                  (should (jcode-emacs-sessions-show session))
                  (should (get-buffer-window input))))
            (error (ert-fail (format "tiny frame signaled: %S" err)))))
      (set-frame-height frame orig-height)
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-window-batch-unchanged ()
  "Batch show keeps the window layout untouched."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-iw-batch"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (before (window-list)))
    (unwind-protect
        (let ((noninteractive t))
          (should (eq (jcode-emacs-sessions-show session) chat))
          (should (equal (window-list) before)))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-input-window)
;;; jcode-emacs-test-input-window.el ends here
