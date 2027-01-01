;;; jcode-emacs-test-info.el --- overview/memory/commits ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for the TUI-style floating info windows: overview from local
;; session/runtime state, memory via runtime_command("memory"), commits
;; via local git log (including empty/non-git state), and key bindings.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-info--ht (&rest kvs)
  "Build a string-keyed hash table from KVS."
  (let ((h (make-hash-table :test 'equal)))
    (while kvs
      (puthash (pop kvs) (pop kvs) h))
    h))

(defun jcode-emacs-test-info--cleanup-buffers ()
  "Kill the three info buffers if they exist."
  (dolist (name (list jcode-emacs-info-overview-buffer-name
                      jcode-emacs-info-memory-buffer-name
                      jcode-emacs-info-commits-buffer-name))
    (let ((buf (get-buffer name)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(defun jcode-emacs-test-info--last-request (ctx req)
  "Return the last request frame named REQ in CTX."
  (car (last (cl-remove-if-not
              (lambda (frame)
                (equal (gethash "req" frame) req))
              (jcode-emacs-test--sent-frames-ctx ctx)))))

(ert-deftest jcode-emacs-test-info-overview-renders-state ()
  "Overview renders session, model, context, todos, side panel and runtime."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-overview"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--session-title session) "Demo"
                (jcode-emacs--session-display-title session) "Demo"
                (jcode-emacs--session-working-dir session) "/workspace/demo"
                (jcode-emacs--session-status session) "idle"
                (jcode-emacs--session-provider session) "anthropic"
                (jcode-emacs--session-model session) "claude-sonnet"
                (jcode-emacs--session-reasoning-effort session) "high"
                (jcode-emacs--session-usage session)
                (jcode-emacs-test-info--ht "prompt_tokens" 12000 "input" 100)
                (jcode-emacs--session-context-cap session) 200000
                (jcode-emacs--session-todos session)
                (jcode-emacs-test-info--ht
                 "todos"
                 (list (jcode-emacs-test-info--ht "status" "completed")
                       (jcode-emacs-test-info--ht "status" "in_progress")))
                (jcode-emacs--session-side-panel session)
                (jcode-emacs-test-info--ht
                 "pages" (list (jcode-emacs-test-info--ht "title" "p1"))))
          (setf (jcode-emacs--connection-capabilities conn)
                '("sessions" "runtime_commands" "runtime_info"))
          (jcode-emacs-info-handle-runtime-info
           session
           (jcode-emacs-test-info--ht
            "provider" "anthropic" "model" "claude-sonnet"
            "reasoning_effort" "high" "auth_method" "oauth"
            "account_label" "me@example"
            "routes" (list (jcode-emacs-test-info--ht
                            "provider" "anthropic" "model" "claude-sonnet"))))
          (let ((buf (jcode-emacs-overview session)))
            (should (equal (buffer-name buf) "*jcode-overview*"))
            (with-current-buffer buf
              (should (eq major-mode 'jcode-emacs-info-mode))
              (should buffer-read-only)
              (let ((text (buffer-string)))
                (should (string-match-p "Session: s-info-overview" text))
                (should (string-match-p "Title: Demo" text))
                (should (string-match-p "Working dir: /workspace/demo" text))
                (should (string-match-p "anthropic/claude-sonnet" text))
                (should (string-match-p "Reasoning effort: high" text))
                (should (string-match-p "Auth: oauth (me@example)" text))
                (should (string-match-p "Context: 12k / 200k" text))
                (should (string-match-p "Todos: 1 done / 2 total" text))
                (should (string-match-p "Side panel: 1 page" text))
                (should (string-match-p
                         "Runtime routes: 1 \\[anthropic/claude-sonnet\\]" text))
                (should (string-match-p "runtime_commands" text))))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-memory-request-and-result ()
  "Memory sends runtime_command memory and renders message/data."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-memory"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-capabilities conn)
                '("sessions" "runtime_commands"))
          (jcode-emacs-memory session)
          (let ((req (jcode-emacs-test-info--last-request ctx "runtime_command")))
            (should req)
            (should (equal (gethash "command" req) "memory"))
            (should (equal (gethash "session_id" req) "s-info-memory"))
            (should (cl-some (lambda (payload)
                               (string-match-p "\"args\":\\[\\]" payload))
                             (reverse (jcode-emacs-test--ctx-sent ctx))))
            (let* ((data (jcode-emacs-test-info--ht
                          "enabled" t "pipeline_active" :json-false
                          "activity"
                          (jcode-emacs-test-info--ht
                           "agent" (jcode-emacs-test-info--ht
                                    "memory_enabled" t)
                           "session" (jcode-emacs-test-info--ht
                                      "memory_injections"
                                      (jcode-emacs-test-info--ht "count" 2)
                                      "messages"
                                      (jcode-emacs-test-info--ht "count" 7)))))
                   (frame (json-encode
                           (list (cons 'v 1)
                                 (cons 'reply_to (gethash "id" req))
                                 (cons 'ev "runtime_command_result")
                                 (cons 'command "memory")
                                 (cons 'data data)
                                 (cons 'message "Memory on")))))
              (jcode-emacs-test--feed-text ctx (concat frame "\n")))
            (let ((text (with-current-buffer jcode-emacs-info-memory-buffer-name
                          (buffer-string))))
              (should (string-match-p "Memory on" text))
              (should (string-match-p "Enabled: true" text))
              (should (string-match-p "Pipeline active: false" text))
              (should (string-match-p "Agent memory_enabled: true" text))
              (should (string-match-p "Memory injections: 2" text))
              (should (string-match-p "Session messages: 7" text))
              (should (string-match-p "\"enabled\"" text)))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-memory-capability-missing ()
  "Memory renders a readable prompt when runtime_commands is missing."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-nocap"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-capabilities conn) '("sessions"))
          (jcode-emacs-memory session)
          (should-not (jcode-emacs-test-info--last-request ctx "runtime_command"))
          (let ((text (with-current-buffer jcode-emacs-info-memory-buffer-name
                        (buffer-string))))
            (should (string-match-p "runtime_commands" text))
            (should (string-match-p "unavailable" text))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-memory-error-frame ()
  "Memory error reply renders a readable failure without signaling."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-merr"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-capabilities conn)
                '("sessions" "runtime_commands"))
          (jcode-emacs-memory session)
          (let* ((req (jcode-emacs-test-info--last-request ctx "runtime_command"))
                 (frame (json-encode
                         (list (cons 'v 1)
                               (cons 'reply_to (gethash "id" req))
                               (cons 'ev "error")
                               (cons 'message "memory backend offline")))))
            (jcode-emacs-test--feed-text ctx (concat frame "\n"))
            (let ((text (with-current-buffer jcode-emacs-info-memory-buffer-name
                          (buffer-string))))
              (should (string-match-p "Memory query failed" text))
              (should (string-match-p "memory backend offline" text)))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-commits-git-repo ()
  "Commits window renders hash, date, author, refs and subject."
  (let* ((dir (make-temp-file "jcode-info-git-" t))
         (ctx (jcode-emacs-test--new-session-ctx "s-info-git"))
         (session (jcode-emacs-test--ctx-session ctx)))
    (unwind-protect
        (progn
          (let ((default-directory dir))
            (should (eq 0 (call-process "git" nil nil nil "init" "-q")))
            (should (eq 0 (call-process "git" nil nil nil "checkout" "-q" "-b"
                                        "testbranch")))
            (should (eq 0 (call-process "git" nil nil nil "config"
                                        "user.name" "Test User")))
            (should (eq 0 (call-process "git" nil nil nil "config"
                                        "user.email" "test@example.com")))
            (with-temp-file (expand-file-name "a.txt" dir)
              (insert "hello\n"))
            (should (eq 0 (call-process "git" nil nil nil "add" "a.txt")))
            (let ((process-environment
                   (append '("GIT_AUTHOR_DATE=2026-01-02T03:04:05+0000"
                             "GIT_COMMITTER_DATE=2026-01-02T03:04:05+0000")
                           process-environment)))
              (should (eq 0 (call-process "git" nil nil nil "commit" "-q"
                                          "-m" "initial commit")))))
          (setf (jcode-emacs--session-working-dir session) dir)
          (let ((buf (jcode-emacs-commits session)))
            (should (equal (buffer-name buf) "*jcode-commits*"))
            (with-current-buffer buf
              (let ((text (buffer-string)))
                (should (string-match-p "initial commit" text))
                (should (string-match-p "Test User" text))
                (should (string-match-p "2026-01-02" text))
                (should (string-match-p "testbranch" text))
                (should (string-match-p "\\b[0-9a-f]\\{7,\\}\\b" text))))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-info-commits-non-git ()
  "Commits window shows a readable empty state outside a git repo."
  (let* ((dir (make-temp-file "jcode-info-nogit-" t))
         (ctx (jcode-emacs-test--new-session-ctx "s-info-nogit"))
         (session (jcode-emacs-test--ctx-session ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--session-working-dir session) dir)
          (let ((buf (jcode-emacs-commits session)))
            (with-current-buffer buf
              (let ((text (buffer-string)))
                (should (string-match-p "Unable to read commits" text))
                (should (string-match-p "git repository\\|Unable" text))))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-info-window-refresh-preserves-layout ()
  "Info windows reuse their window on refresh and keep the input window."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-win"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (setf (jcode-emacs--connection-capabilities conn)
                '("sessions" "runtime_commands" "runtime_info"))
          (dolist (spec (list (list #'jcode-emacs-overview
                                    jcode-emacs-info-overview-buffer-name)
                              (list #'jcode-emacs-memory
                                    jcode-emacs-info-memory-buffer-name)
                              (list #'jcode-emacs-commits
                                    jcode-emacs-info-commits-buffer-name)))
            (delete-other-windows)
            (jcode-emacs-sessions-show session)
            (should (get-buffer-window input))
            (funcall (nth 0 spec) session)
            (let ((info-buf (get-buffer (nth 1 spec))))
              (should info-buf)
              (should (eq (window-buffer (selected-window)) info-buf))
              (let ((windows-before (length (window-list))))
                (with-current-buffer info-buf
                  (jcode-emacs-info-refresh))
                (should (= (length (window-list)) windows-before))
                (should (eq (window-buffer (selected-window)) info-buf))
                (should (= (cl-count-if
                            (lambda (w) (eq (window-buffer w) info-buf))
                            (window-list))
                           1))
                (should (get-buffer-window input))
                (with-current-buffer info-buf
                  (quit-window))
                (should (get-buffer-window input))
                (should (get-buffer-window chat))))
            (jcode-emacs-test-info--cleanup-buffers)))
      (set-window-configuration config)
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-overview-refreshes-runtime-info ()
  "Each overview open requests a fresh runtime_info when supported."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-runtime"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (setf (jcode-emacs--connection-capabilities conn)
                '("sessions" "runtime_info"))
          (jcode-emacs-overview session)
          (jcode-emacs-overview session)
          (let ((count 0))
            (dolist (frame (jcode-emacs-test--sent-frames-ctx ctx))
              (when (equal (gethash "req" frame) "get_runtime_info")
                (setq count (1+ count))))
            (should (= count 2))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-commits-empty-repo ()
  "Commits window shows (no commits) for an empty git repository."
  (let* ((dir (make-temp-file "jcode-info-empty-" t))
         (ctx (jcode-emacs-test--new-session-ctx "s-info-empty"))
         (session (jcode-emacs-test--ctx-session ctx)))
    (unwind-protect
        (progn
          (let ((default-directory dir))
            (should (eq 0 (call-process "git" nil nil nil "init" "-q"))))
          (setf (jcode-emacs--session-working-dir session) dir)
          (let ((buf (jcode-emacs-commits session)))
            (with-current-buffer buf
              (let ((text (buffer-string)))
                (should (string-match-p "(no commits)" text))
                (should-not (string-match-p "Unable to read commits" text))))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx)
      (ignore-errors (delete-directory dir t)))))

(ert-deftest jcode-emacs-test-info-keybindings ()
  "Command map and info mode map bind O/M/G and g/q."
  (should (eq (lookup-key jcode-emacs-command-map (kbd "O"))
              'jcode-emacs-overview))
  (should (eq (lookup-key jcode-emacs-command-map (kbd "M"))
              'jcode-emacs-memory))
  (should (eq (lookup-key jcode-emacs-command-map (kbd "G"))
              'jcode-emacs-commits))
  (should (eq (lookup-key jcode-emacs-info-mode-map (kbd "g"))
              'jcode-emacs-info-refresh))
  (should (eq (lookup-key jcode-emacs-info-mode-map (kbd "q"))
              'quit-window)))

(ert-deftest jcode-emacs-test-info-posframe-unavailable-by-default ()
  "Posframe is unavailable without the variable and falls back normally."
  (let ((jcode-emacs-use-posframe nil))
    (should-not (jcode-emacs-info--posframe-available-p)))
  ;; Even when enabled, a text terminal or missing package degrades.
  (let ((jcode-emacs-use-posframe t))
    (should-not (jcode-emacs-info--posframe-available-p))))

(ert-deftest jcode-emacs-test-info-posframe-fake-package-displays ()
  "With a stubbed posframe, `jcode-emacs-overview' records the posframe buffer."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-posframe"))
         (session (jcode-emacs-test--ctx-session ctx))
         (shown nil))
    (unwind-protect
        (cl-letf* (((symbol-function 'posframe-show)
                    (lambda (buf &rest _)
                      (push buf shown)))
                   ((symbol-function 'posframe-hide)
                    (lambda (&rest _) t))
                   ((symbol-function 'posframe-poshandler-frame-corner)
                    (lambda (&rest _) nil))
                   ((symbol-function 'display-graphic-p) (lambda (&optional _) t))
                   (jcode-emacs-use-posframe t))
          (setf (jcode-emacs--session-working-dir session) "/workspace/demo")
          (let ((buf (jcode-emacs-info--render-overview session)))
            (let ((noninteractive nil))
              (jcode-emacs-info--posframe-display buf))
            (should (eq (car shown) buf))
            (should (eq jcode-emacs-info--posframe-buffer buf))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-info-posframe-error-degrades-to-window ()
  "A posframe failure falls back to a normal window display."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-info-posframe-err"))
         (session (jcode-emacs-test--ctx-session ctx))
         (fallback nil))
    (unwind-protect
        (cl-letf* (((symbol-function 'posframe-show)
                    (lambda (&rest _) (error "boom")))
                   ((symbol-function 'jcode-emacs-info--pop-up-without-replacing)
                    (lambda (buf) (setq fallback buf) buf))
                   ((symbol-function 'display-graphic-p) (lambda (&optional _) t))
                   (jcode-emacs-use-posframe t))
          (setf (jcode-emacs--session-working-dir session) "/workspace/demo")
          (let ((buf (jcode-emacs-info--render-overview session)))
            (let ((noninteractive nil))
              (jcode-emacs-info--display buf 'no-select))
            (should (eq fallback buf))))
      (jcode-emacs-test-info--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-info)

;;; jcode-emacs-test-info.el ends here
