;;; jcode-emacs-test-header-split.el --- transcript/input header split ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #25: transcript header keeps title/status/ctx/usage/bg
;; and the paused-follow hint; input header carries only model + working
;; directory (with missing-dir warning) and keeps its mode-line status.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-header-split--frame (ev fields)
  "Build a hash-table event frame for EV and alist FIELDS."
  (let ((frame (make-hash-table :test 'equal)))
    (puthash "v" 1 frame)
    (puthash "ev" ev frame)
    (dolist (field fields)
      (puthash (car field) (cdr field) frame))
    frame))

(defun jcode-emacs-test-header-split--set-model (session provider model effort)
  "Set PROVIDER/MODEL/EFFORT on SESSION."
  (setf (jcode-emacs--session-provider session) provider
        (jcode-emacs--session-model session) model
        (jcode-emacs--session-reasoning-effort session) effort))

(ert-deftest jcode-emacs-test-header-split-transcript-segments ()
  "Transcript header keeps title/status/ctx/usage but drops model/dir."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-hsplit-tx"))
         (session (jcode-emacs-test--ctx-session ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-hsplit-tx-" t)))
         (usage (make-hash-table :test 'equal))
         (turn-usage (make-hash-table :test 'equal)))
    (unwind-protect
        (progn
          (puthash "prompt_tokens" 1000 usage)
          (puthash "input" 100 turn-usage)
          (puthash "output" 20 turn-usage)
          (setf (jcode-emacs--session-display-title session) "Demo"
                (jcode-emacs--session-status session) "generating"
                (jcode-emacs--session-connection-phase session) "streaming"
                (jcode-emacs--session-usage session) usage
                (jcode-emacs--session-context-cap session) 4000
                (jcode-emacs--session-last-turn-usage session) turn-usage
                (jcode-emacs--session-working-dir session) dir)
          (jcode-emacs-test-header-split--set-model
           session "anthropic" "claude-opus-5" "high")
          (let ((header (jcode-emacs-session-header-line session)))
            (should (string-match-p "\\[Demo\\]" header))
            (should (string-match-p "generating (streaming)" header))
            (should (string-match-p "ctx 1k/4k (25%)" header))
            (should (string-match-p "in 100 / out 20" header))
            (should-not (string-match-p "anthropic/claude-opus-5" header))
            (should-not (string-match-p (regexp-quote dir) header)))
          (with-current-buffer (jcode-emacs--session-buffer session)
            (let ((rendered (eval (cadr header-line-format) t)))
              (should (string-match-p "\\[Demo\\]" rendered))
              (should-not (string-match-p "anthropic/claude-opus-5" rendered))
              (should-not (string-match-p (regexp-quote dir) rendered)))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-header-split-input-model-dir-and-warning ()
  "Input header shows model+effort and dir; missing dir warns; mode-line stays."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-hsplit-in"))
         (session (jcode-emacs-test--ctx-session ctx))
         (dir (file-name-as-directory (make-temp-file "jcode-hsplit-in-" t)))
         (root (file-name-as-directory (make-temp-file "jcode-hsplit-miss-" t)))
         (missing (expand-file-name "gone/" root))
         (other (file-name-as-directory (make-temp-file "jcode-hsplit-other-" t)))
         (default-directory other))
    (unwind-protect
        (progn
          (jcode-emacs-test-header-split--set-model
           session "anthropic" "claude-opus-5" "high")
          (setf (jcode-emacs--session-working-dir session) dir)
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p "◆ anthropic/claude-opus-5 (high)"
                                    input-header))
            (should (string-match-p (regexp-quote dir) input-header))
            (should-not (string-match-p "ctx " input-header))
            (should-not (string-match-p "generating" input-header))
            (should-not (string-match-p "\\[ready\\]" input-header)))
          ;; Input buffer's own header-line-format and mode-line status.
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (should (string-match-p
                     "anthropic/claude-opus-5 (high)"
                     (eval (cadr header-line-format) t)))
            (should (string-match-p
                     "\\[ready\\]"
                     (eval (cadr mode-line-process) t))))
          ;; Missing historical directory: warning suffix + warning face.
          (setf (jcode-emacs--session-working-dir session) missing)
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p (regexp-quote missing) input-header))
            (should (string-match-p "目录不存在" input-header))
            (should (eq (get-text-property
                         (string-match "目录不存在" input-header)
                         'face input-header)
                        'jcode-emacs-warning-face))
            (should-not (string-match-p (regexp-quote other) input-header)))
          (let ((tx-header (jcode-emacs-session-header-line session)))
            (should-not (string-match-p (regexp-quote missing) tx-header))
            (should-not (string-match-p "目录不存在" tx-header))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t))
      (ignore-errors (delete-directory root t))
      (ignore-errors (delete-directory other t)))))

(ert-deftest jcode-emacs-test-header-split-follow-hint-only-transcript ()
  "Paused-follow hint appears in the transcript header, never the input one."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-hsplit-follow"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buffer (jcode-emacs--session-buffer session))
         (dir (file-name-as-directory (make-temp-file "jcode-hsplit-follow-" t)))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-follow-output t))
          (setf (jcode-emacs--session-working-dir session) dir)
          (delete-other-windows)
          (set-window-buffer (selected-window) buffer)
          (select-window (selected-window))
          (set-buffer buffer)
          (with-current-buffer buffer
            (jcode-emacs-render-user-message
             session (mapconcat (lambda (i) (format "line %02d" i))
                                (number-sequence 1 40) "\n")))
          (set-window-start (selected-window) 1)
          (set-window-point (selected-window) 1)
          (with-current-buffer buffer
            (jcode-emacs-render-follow-post-command))
          (should (window-parameter (selected-window)
                                    'jcode-emacs-follow-paused))
          (should (string-match-p "暂停跟随"
                                  (jcode-emacs-session-header-line session)))
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p (regexp-quote dir) input-header))
            (should-not (string-match-p "暂停跟随" input-header))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-header-split-refresh-both-buffers ()
  "model_info and attach refresh both header buffers through one refresh path."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-hsplit-refresh"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (dir (file-name-as-directory (make-temp-file "jcode-hsplit-refresh-" t)))
         (info (make-hash-table :test 'equal))
         (forced nil))
    (unwind-protect
        (cl-letf (((symbol-function 'force-mode-line-update)
                   (lambda (&optional _all)
                     (push (current-buffer) forced)
                     nil)))
          (jcode-emacs-session-route-event
           "model_info"
           (jcode-emacs-test-header-split--frame
            "model_info"
            '(("session_id" . "s-hsplit-refresh")
              ("provider" . "openai") ("model" . "gpt-5"))))
          (jcode-emacs-session-flush session)
          (setq forced nil)
          (puthash "session_id" "s-hsplit-refresh" info)
          (puthash "title" "Refreshed" info)
          (puthash "working_dir" dir info)
          (puthash "status" "idle" info)
          (jcode-emacs-sessions-handle-attached
           (jcode-emacs-test-header-split--frame "attached"
                                                 (list (cons "session" info)))
           conn)
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p "openai/gpt-5" input-header))
            (should (string-match-p (regexp-quote dir) input-header))
            (should-not (string-match-p "openai/gpt-5"
                                        (jcode-emacs-session-header-line session)))
            (should-not (string-match-p (regexp-quote dir)
                                        (jcode-emacs-session-header-line session))))
          (should (memq chat forced))
          (should (memq input forced))
          (with-current-buffer chat
            (should-not (string-match-p "openai/gpt-5"
                                        (eval (cadr header-line-format) t))))
          (with-current-buffer input
            (should (string-match-p "openai/gpt-5"
                                    (eval (cadr header-line-format) t)))
            (should (string-match-p (regexp-quote dir)
                                    (eval (cadr header-line-format) t)))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-header-split-null-session-empty ()
  "Both header-line functions return an empty string for nil session."
  (should (string-empty-p (jcode-emacs-session-header-line nil)))
  (should (string-empty-p (jcode-emacs-input-header-line nil))))

(ert-deftest jcode-emacs-test-header-split-untitled-dir-basename ()
  "Untitled session shows dir basename in transcript, never the full path."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-hsplit-untitled"))
         (session (jcode-emacs-test--ctx-session ctx))
         (root (file-name-as-directory (make-temp-file "jcode-hsplit-root-" t)))
         (dir (file-name-as-directory (expand-file-name "proj" root)))
         (info (make-hash-table :test 'equal)))
    (unwind-protect
        (progn
          (make-directory dir t)
          ;; SessionInfo without "title": display-title falls back to working_dir.
          (puthash "session_id" "s-hsplit-untitled" info)
          (puthash "working_dir" dir info)
          (puthash "status" "idle" info)
          (jcode-emacs-sessions-apply-info session info)
          (should (equal (jcode-emacs--session-display-title session) dir))
          (let ((tx-header (jcode-emacs-session-header-line session))
                (in-header (jcode-emacs-input-header-line session)))
            (should-not (string-match-p (regexp-quote dir) tx-header))
            (should (string-match-p "\\[proj\\]" tx-header))
            (should (string-match-p (regexp-quote dir) in-header))))
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory root t)))))

(provide 'jcode-emacs-test-header-split)

;;; jcode-emacs-test-header-split.el ends here
