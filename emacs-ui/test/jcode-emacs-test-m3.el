;;; jcode-emacs-test-m3.el --- M3 session/panel/command tests -*- lexical-binding: t; -*-

;;; Commentary:

;; M3 acceptance tests: session picker list/format/open reuse without
;; archive, todo/side-panel whole-snapshot replacement and empty-panel
;; close, clear vs cls, header-line model/status/context/turn usage,
;; rewind/compact/model/image/todo commands and session lifecycle.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-m3--ht (&rest kvs)
  "Build a hash table from string key/value pairs KVS."
  (let ((h (make-hash-table :test 'equal)))
    (while kvs
      (puthash (pop kvs) (pop kvs) h))
    h))

(defun jcode-emacs-test-m3--alist (&rest kvs)
  "Build a symbol-keyed alist from key/value pairs KVS for JSON encoding."
  (let (out)
    (while kvs
      (push (cons (intern (pop kvs)) (pop kvs)) out))
    (nreverse out)))

(defun jcode-emacs-test-m3--feed-reply (ctx reply-to ev fields)
  "Feed a JSON reply frame for REPLY-TO with event EV and FIELDS into CTX."
  (let ((frame (append (list (cons 'v 1)
                             (cons 'reply_to reply-to)
                             (cons 'ev ev))
                       fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))))

(defun jcode-emacs-test-m3--event (ctx ev fields)
  "Feed a JSON event frame for EV with FIELDS into CTX."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (frame (append (list (cons 'v 1)
                              (cons 'ev ev)
                              (cons 'session_id
                                    (jcode-emacs--session-id session)))
                        fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))))

(defun jcode-emacs-test-m3--route (ctx ev fields)
  "Route a direct hash-table event EV with string-key FIELDS on CTX."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (frame (make-hash-table :test 'equal)))
    (puthash "v" 1 frame)
    (puthash "ev" ev frame)
    (puthash "session_id" (jcode-emacs--session-id session) frame)
    (let ((rest fields))
      (while rest
        (puthash (pop rest) (pop rest) frame)))
    (jcode-emacs-session-route-event ev frame)
    (jcode-emacs-session-flush session)))

(defun jcode-emacs-test-m3--sent (ctx &optional req)
  "Return CTX's sent frames, optionally filtered by request name REQ."
  (let ((frames (jcode-emacs-test--sent-frames-ctx ctx)))
    (if req
        (cl-remove-if-not (lambda (f) (equal (gethash "req" f) req)) frames)
      frames)))

(defun jcode-emacs-test-m3--last-sent (ctx req)
  "Return the most recent sent request frame named REQ in CTX."
  (car (last (jcode-emacs-test-m3--sent ctx req))))

(defun jcode-emacs-test-m3--buffer-text (session)
  "Return SESSION's transcript buffer contents."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (buffer-string)))

(defun jcode-emacs-test-m3--cleanup-session (id)
  "Unregister session ID and kill its buffers."
  (let ((session (jcode-emacs-session-get id)))
    (when session
      (when (jcode-emacs--session-flush-timer session)
        (cancel-timer (jcode-emacs--session-flush-timer session))
        (setf (jcode-emacs--session-flush-timer session) nil))
      (jcode-emacs-session-unregister session)
      (dolist (buf (list (jcode-emacs--session-buffer session)
                         (jcode-emacs--session-input-buffer session)))
        (when (buffer-live-p buf)
          (kill-buffer buf)))
      (setf (jcode-emacs--session-buffer session) nil
            (jcode-emacs--session-input-buffer session) nil))))

(defun jcode-emacs-test-m3--info (&rest kvs)
  "Build a SessionInfo hash table from string key/value KVS."
  (apply #'jcode-emacs-test-m3--ht kvs))

(defun jcode-emacs-test-m3--info-alist (&rest kvs)
  "Build a SessionInfo alist from string key/value KVS for JSON."
  (apply #'jcode-emacs-test-m3--alist kvs))

(ert-deftest jcode-emacs-test-m3-picker-format-and-reuse ()
  "Picker formats titles/flags, hides archived, reuses buffers without archive."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3"))
        (jcode-emacs-sessions--cache nil))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (conn (jcode-emacs-test--ctx-conn ctx))
               (info-a (jcode-emacs-test-m3--info
                        "session_id" "a" "title" nil
                        "working_dir" "/tmp/proj" "status" "idle"
                        "updated_at_ms" 1700000000000
                        "saved" t "archived" :false))
               (info-b (jcode-emacs-test-m3--info
                        "session_id" "b" "title" "Long Chat"
                        "working_dir" "/work" "status" "idle"
                        "updated_at_ms" 1700000100000
                        "saved" :false "archived" t))
               (info-c (jcode-emacs-test-m3--info
                        "session_id" "c" "title" ""
                        "working_dir" nil "status" "idle"
                        "updated_at_ms" 1700000200000
                        "saved" :false "archived" :false)))
          ;; Display-title fallback: working_dir, then 未命名.
          (should (equal (jcode-emacs-sessions-display-title info-a)
                         "/tmp/proj"))
          (should (equal (jcode-emacs-sessions-display-title info-b)
                         "Long Chat"))
          (should (equal (jcode-emacs-sessions-display-title info-c)
                         "未命名"))
          ;; Candidate string carries directory/time/saved/archived flags.
          (let ((cand-a (jcode-emacs-sessions-format-candidate info-a))
                (cand-b (jcode-emacs-sessions-format-candidate info-b)))
            (should (string-match-p "/tmp/proj" cand-a))
            (should (string-match-p "\\[saved\\]" cand-a))
            (should (string-match-p
                     "[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\} [0-9]\\{2\\}:[0-9]\\{2\\}"
                     cand-a))
            (should (string-match-p "Long Chat" cand-b))
            (should (string-match-p "\\[archived\\]" cand-b))
            (should-not (string-match-p "\\[saved\\]" cand-b)))
          ;; Cache: saved first, archived hidden unless requested.
          (jcode-emacs-sessions-handle-sessions
           (jcode-emacs-test-m3--ht
            "sessions" (list info-a info-b info-c)))
          (let ((cands (jcode-emacs-sessions-candidates)))
            (should (= (length cands) 2))
            (should (equal (gethash "session_id" (cdar cands)) "a"))
            (should-not (cl-find-if
                         (lambda (pair)
                           (equal (gethash "session_id" (cdr pair)) "b"))
                         cands)))
          (let ((cands (jcode-emacs-sessions-candidates t)))
            (should (= (length cands) 3))
            (should (cl-find-if
                     (lambda (pair)
                       (equal (gethash "session_id" (cdr pair)) "b"))
                     cands)))
          ;; Duplicate open reuses the same live buffer.
          (let* ((buf1 (jcode-emacs--session-buffer session))
                 (s1 (jcode-emacs-sessions-open session))
                 (s2 (jcode-emacs-sessions-open (jcode-emacs--session-id session))))
            (should (eq s1 session))
            (should (eq s2 session))
            (should (eq (jcode-emacs--session-buffer session) buf1))
            ;; Killing the transcript buffer only detaches; no archive call.
            (kill-buffer buf1)
            (should-not (jcode-emacs--session-buffer session))
            (should-not (jcode-emacs-test-m3--sent ctx "archive_session"))
            ;; Reopening recreates a live buffer without any request.
            (let ((before (length (jcode-emacs-test-m3--sent ctx))))
              (jcode-emacs-sessions-open session)
              (should (buffer-live-p (jcode-emacs--session-buffer session)))
              (should (= (length (jcode-emacs-test-m3--sent ctx)) before))))
          ;; Picker flow: list_sessions -> sessions -> completing-read ->
          ;; attach_session -> attached -> get_history.
          (let (chosen)
            (cl-letf (((symbol-function 'completing-read)
                       (lambda (_prompt candidates &rest _rest)
                         (setq chosen (caar candidates))
                         chosen)))
              (jcode-emacs-session-picker conn)
              (let* ((list-req (jcode-emacs-test-m3--last-sent
                                ctx "list_sessions"))
                     (list-id (gethash "id" list-req)))
                (should list-req)
                (jcode-emacs-test-m3--feed-reply
                 ctx list-id "sessions"
                 (list
                  (cons 'sessions
                        (vector
                         (jcode-emacs-test-m3--info-alist
                          "session_id" "a" "title" nil
                          "working_dir" "/tmp/proj" "status" "idle"
                          "updated_at_ms" 1700000000000
                          "saved" t "archived" :false)
                         (jcode-emacs-test-m3--info-alist
                          "session_id" "b" "title" "Long Chat"
                          "working_dir" "/work" "status" "idle"
                          "updated_at_ms" 1700000100000
                          "saved" :false "archived" t)
                         (jcode-emacs-test-m3--info-alist
                          "session_id" "c" "title" ""
                          "working_dir" nil "status" "idle"
                          "updated_at_ms" 1700000200000
                          "saved" :false "archived" :false)))))
                (should chosen)
                (let* ((attach-req (jcode-emacs-test-m3--last-sent
                                    ctx "attach_session"))
                       (attach-id (gethash "id" attach-req)))
                  (should attach-req)
                  (should (equal (gethash "session_id" attach-req) "a"))
                  (should (equal chosen
                                 (caar (jcode-emacs-sessions-candidates))))
                  (jcode-emacs-test-m3--feed-reply
                   ctx attach-id "attached"
                   (list (cons 'session
                               (jcode-emacs-test-m3--info-alist
                                "session_id" "a" "title" nil
                                "working_dir" "/tmp/proj" "status" "idle"
                                "updated_at_ms" 1700000000000
                                "saved" t "archived" :false))))
                  (let ((picked (jcode-emacs-session-get "a")))
                    (should picked)
                    (should (buffer-live-p (jcode-emacs--session-buffer picked)))
                    (should (equal (jcode-emacs--session-working-dir picked)
                                   "/tmp/proj"))
                    (should (jcode-emacs-test-m3--sent ctx "get_history"))
                    ;; Attaching again reuses the picked session's buffer.
                    (let ((picked-buf (jcode-emacs--session-buffer picked)))
                      (jcode-emacs-sessions-attach conn "a")
                      (let* ((req (jcode-emacs-test-m3--last-sent
                                   ctx "attach_session"))
                             (new-id (gethash "id" req)))
                        (jcode-emacs-test-m3--feed-reply
                         ctx new-id "attached"
                         (list (cons 'session
                                     (jcode-emacs-test-m3--info-alist
                                      "session_id" "a" "title" nil
                                      "working_dir" "/tmp/proj"
                                      "status" "idle" "saved" t
                                      "archived" :false))))
                        (should (eq (jcode-emacs--session-buffer picked)
                                    picked-buf))))))))))
      (jcode-emacs-test-m3--cleanup-session "a")
      (setq jcode-emacs-sessions--cache nil)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-snapshot-replacement ()
  "todo_state and side_panel_state replace whole snapshots; empty closes panel."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          ;; First todo snapshot includes plan and two items.
          (jcode-emacs-test-m3--route
           ctx "todo_state"
           (list
            "state"
            (jcode-emacs-test-m3--ht
             "todos"
             (list (jcode-emacs-test-m3--ht
                    "id" "t1" "content" "Task one" "status" "pending"
                    "priority" "high")
                   (jcode-emacs-test-m3--ht
                    "id" "t2" "content" "Task two" "status" "completed"
                    "priority" "low"))
             "plan"
             (jcode-emacs-test-m3--ht
              "title" "Ship M3" "user_intention" "daily usable"
              "understands_user_intent" "clear"))))
          (let ((todo-text (with-current-buffer (get-buffer "*jcode-todos*")
                             (buffer-string))))
            (should (string-match-p "Task one" todo-text))
            (should (string-match-p "Task two" todo-text))
            (should (string-match-p "Ship M3" todo-text))
            (should (string-match-p "daily usable" todo-text))
            (should (string-match-p "\\[○\\] (pending) Task one" todo-text))
            (should (string-match-p "\\[✓\\] (completed) Task two" todo-text)))
          ;; Replacement snapshot drops old todos and old plan.
          (jcode-emacs-test-m3--route
           ctx "todo_state"
           (list
            "state"
            (jcode-emacs-test-m3--ht
             "todos" (list (jcode-emacs-test-m3--ht
                            "id" "t3" "content" "Replacement task"
                            "status" "in_progress" "priority" "high"))
             "plan" (jcode-emacs-test-m3--ht "title" "New plan"))))
          (let ((todo-text (with-current-buffer (get-buffer "*jcode-todos*")
                             (buffer-string))))
            (should (string-match-p "Replacement task" todo-text))
            (should (string-match-p "New plan" todo-text))
            (should-not (string-match-p "Task one" todo-text))
            (should-not (string-match-p "Task two" todo-text))
            (should-not (string-match-p "Ship M3" todo-text)))
          ;; Side panel: first snapshot has two pages; focused marker shown.
          (jcode-emacs-test-m3--route
           ctx "side_panel_state"
           (list
            "snapshot"
            (jcode-emacs-test-m3--ht
             "focused_page_id" "p1"
             "pages"
             (list (jcode-emacs-test-m3--ht
                    "id" "p1" "title" "Doc One" "file_path" "doc.md"
                    "content" "# Doc One\nhello")
                   (jcode-emacs-test-m3--ht
                    "id" "p2" "title" "Doc Two" "file_path" "two.md"
                    "content" "second page")))))
          (let ((panel-text (with-current-buffer (get-buffer "*jcode-side-panel*")
                              (buffer-string))))
            (should (string-match-p "Doc One" panel-text))
            (should (string-match-p "hello" panel-text))
            (should (string-match-p "\\[focused\\]" panel-text))
            (should (string-match-p "second page" panel-text)))
          ;; Replacement snapshot removes old pages.
          (jcode-emacs-test-m3--route
           ctx "side_panel_state"
           (list
            "snapshot"
            (jcode-emacs-test-m3--ht
             "focused_page_id" "p3"
             "pages"
             (list (jcode-emacs-test-m3--ht
                    "id" "p3" "title" "Doc Three" "file_path" "three.md"
                    "content" "fresh content")))))
          (let ((panel-text (with-current-buffer (get-buffer "*jcode-side-panel*")
                              (buffer-string))))
            (should (string-match-p "Doc Three" panel-text))
            (should (string-match-p "fresh content" panel-text))
            (should-not (string-match-p "Doc One" panel-text))
            (should-not (string-match-p "second page" panel-text)))
          ;; Empty snapshot closes the window and kills the panel buffer.
          (let ((panel-buf (get-buffer "*jcode-side-panel*")))
            (delete-other-windows)
            (set-window-buffer (selected-window) panel-buf)
            (split-window)
            (should (get-buffer-window panel-buf))
            (jcode-emacs-test-m3--route
             ctx "side_panel_state"
             (list "snapshot"
                   (jcode-emacs-test-m3--ht "focused_page_id" nil
                                            "pages" nil)))
            (should-not (get-buffer-window panel-buf))
            (should-not (buffer-live-p panel-buf))
            (should (null (gethash "pages"
                                   (jcode-emacs--session-side-panel session))))))
      (delete-other-windows)
      (dolist (name (list "*jcode-todos*" "*jcode-side-panel*"))
        (when (get-buffer name) (kill-buffer name)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-clear-vs-cls ()
  "cls clears only the view; clear sends `clear' and resets the transcript."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-m3--event
           ctx "text_delta" '((text . "hello") (message_id . "m1")))
          (jcode-emacs-session-flush session)
          (should (string-match-p "hello" (jcode-emacs-test-m3--buffer-text session)))
          ;; cls: empties the buffer, sends no request.
          (let ((before (length (jcode-emacs-test-m3--sent ctx))))
            (jcode-emacs-clear-view session)
            (should (string-empty-p
                     (jcode-emacs-test-m3--buffer-text session)))
            (should (= (length (jcode-emacs-test-m3--sent ctx)) before))
            (should-not (jcode-emacs-test-m3--sent ctx "clear")))
          ;; Repopulate and clear: sends clear and empties state.
          (jcode-emacs-test-m3--event
           ctx "text_delta" '((text . "again") (message_id . "m2")))
          (jcode-emacs-session-flush session)
          (should (string-match-p "again" (jcode-emacs-test-m3--buffer-text session)))
          (let ((before (length (jcode-emacs-test-m3--sent ctx))))
            (jcode-emacs-clear session)
            (should (string-empty-p
                     (jcode-emacs-test-m3--buffer-text session)))
            (should (= (length (jcode-emacs-test-m3--sent ctx)) (1+ before)))
            (let ((req (jcode-emacs-test-m3--last-sent ctx "clear")))
              (should req)
              (should (equal (gethash "session_id" req) "s-m3")))
            (should-not (jcode-emacs--session-messages session))
            (should (= (hash-table-count (jcode-emacs--session-blocks session))
                       0))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-header-line ()
  "Header line shows model, status, context usage and latest turn usage."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-m3--route
           ctx "model_info"
           (list "provider" "anthropic" "model" "claude-opus-5"
                 "reasoning_effort" "high"))
          (jcode-emacs-test-m3--route
           ctx "context_cap_changed"
           (list "max_context_tokens" 200000 "effective_budget" 200000))
          (jcode-emacs-test-m3--route
           ctx "token_usage"
           (list "input" 10000 "output" 500 "prompt_tokens" 12000
                 "effective_budget" 200000))
          (jcode-emacs-test-m3--route
           ctx "session_status" (list "status" "generating"))
          (jcode-emacs-test-m3--route
           ctx "connection_phase" (list "phase" "streaming"))
          (let ((header (jcode-emacs-session-header-line session)))
            (should-not (string-match-p "anthropic/claude-opus-5" header))
            (should (string-match-p "generating (streaming)" header))
            (should (string-match-p "ctx 12k/200k (6%)" header))
            (should (string-match-p "in 10000 / out 500" header)))
          (should (string-match-p "anthropic/claude-opus-5 (high)"
                                  (jcode-emacs-input-header-line session)))
          ;; context_cap_changed updates the percentage denominator.
          (jcode-emacs-test-m3--route
           ctx "context_cap_changed"
           (list "max_context_tokens" nil "effective_budget" 100000))
          (should (string-match-p "ctx 12k/100k (12%)"
                                  (jcode-emacs-session-header-line session)))
          ;; A newer token_usage replaces both ctx and turn usage.
          (jcode-emacs-test-m3--route
           ctx "token_usage"
           (list "input" 3000 "output" 200 "prompt_tokens" 3000
                 "effective_budget" 100000))
          (let ((header (jcode-emacs-session-header-line session)))
            (should (string-match-p "ctx 3k/100k (3%)" header))
            (should (string-match-p "in 3000 / out 200" header)))
          ;; Header updates through the buffer-local header-line-format too.
          (with-current-buffer (jcode-emacs--session-buffer session)
            (should-not (string-match-p
                         "claude-opus-5"
                         (eval (cadr header-line-format) t))))
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (should (string-match-p
                     "claude-opus-5"
                     (eval (cadr header-line-format) t)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-command-map-help-and-rewind ()
  "C-c j map and help exist; rewind selects a message and sends `rewind'."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (with-current-buffer (jcode-emacs--session-buffer session)
            (should (eq (key-binding (kbd "C-c j h")) #'jcode-emacs-help))
            (should (eq (key-binding (kbd "C-c j s")) #'jcode-emacs-session-picker))
            (should (eq (key-binding (kbd "C-c j n")) #'jcode-emacs-new-session))
            (should (eq (key-binding (kbd "C-c j c")) #'jcode-emacs-clear))
            (should (eq (key-binding (kbd "C-c j l")) #'jcode-emacs-clear-view))
            (should (eq (key-binding (kbd "C-c j a")) #'jcode-emacs-archive-session))
            (should (eq (key-binding (kbd "C-c j r")) #'jcode-emacs-restore-session))
            (should (eq (key-binding (kbd "C-c j R")) #'jcode-emacs-rename-session))
            (should (eq (key-binding (kbd "C-c j v")) #'jcode-emacs-attach-image))
            (should (eq (key-binding (kbd "C-c j m")) #'jcode-emacs-select-model))
            (should (eq (key-binding (kbd "C-c j o")) #'jcode-emacs-todos))
            (should (eq (key-binding (kbd "C-c j I")) #'jcode-emacs-insert-todos)))
          ;; No global C-c j binding is stolen by require.
          (should-not (lookup-key global-map (kbd "C-c j")))
          (let ((help (jcode-emacs-help)))
            (should (buffer-live-p help))
            (with-current-buffer help
              (let ((text (buffer-string)))
                (should (string-match-p "C-c j" text))
                (should (string-match-p "jcode-emacs-session-picker" text))
                (should (string-match-p "jcode-emacs-clear" text))
                (should (string-match-p "describe-mode" text)))))
          ;; Rewind: history renders three blocks; selecting index 2 sends
          ;; rewind with message_index 2, and Ok triggers get_history.
          (jcode-emacs-test-m3--route
           ctx "history"
           (list "messages"
                 (list (jcode-emacs-test-m3--ht "role" "user" "content" "hello")
                       (jcode-emacs-test-m3--ht "role" "assistant" "content" "hi there")
                       (jcode-emacs-test-m3--ht "role" "user" "content" "next"))))
          (cl-letf (((symbol-function 'completing-read)
                     (lambda (_prompt candidates &rest _rest)
                       (let ((hit (cl-find-if
                                   (lambda (pair)
                                     (string-prefix-p "2:" (car pair)))
                                   candidates)))
                         (and hit (car hit))))))
            (jcode-emacs-rewind session))
          (let ((req (jcode-emacs-test-m3--last-sent ctx "rewind")))
            (should req)
            (should (equal (gethash "session_id" req) "s-m3"))
            (should (= (gethash "message_index" req) 2))
            (let ((before (length (jcode-emacs-test-m3--sent ctx "get_history"))))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" req) "ok" nil)
              (should (= (length (jcode-emacs-test-m3--sent ctx "get_history"))
                         (1+ before))))))
      (when (get-buffer "*jcode-emacs-help*")
        (kill-buffer "*jcode-emacs-help*"))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-compact-model-image-todos ()
  "compact/model/image/todo commands send the right requests and render."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3"))
        (image-file (make-temp-file "jcode-m3-" nil ".png")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (with-temp-file image-file
            (set-buffer-multibyte nil)
            (insert (unibyte-string 137 80 78 71 13 10 26 10)))
          ;; compact: request -> compacted reply -> notice + get_history.
          (jcode-emacs-compact session)
          (let ((req (jcode-emacs-test-m3--last-sent ctx "compact")))
            (should req)
            (should (equal (gethash "session_id" req) "s-m3"))
            (let ((before (length (jcode-emacs-test-m3--sent ctx "get_history"))))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" req) "compacted"
               (list (cons 'session_id "s-m3")
                     (cons 'message "scheduled later")))
              (should (string-match-p
                       "压缩已接受，稍后生效"
                       (jcode-emacs-test-m3--buffer-text session)))
              (should (string-match-p
                       "scheduled later"
                       (jcode-emacs-test-m3--buffer-text session)))
              (should (= (length (jcode-emacs-test-m3--sent ctx "get_history"))
                         (1+ before)))
              ;; Feed the history reply; transcript is rebuilt.
              (let ((hist-req (jcode-emacs-test-m3--last-sent
                               ctx "get_history")))
                (jcode-emacs-test-m3--feed-reply
                 ctx (gethash "id" hist-req) "history"
                 (list (cons 'session_id "s-m3")
                       (cons 'messages
                             (vector
                              (jcode-emacs-test-m3--alist
                               "role" "user" "content" "after compact")))))
                (should (string-match-p
                         "after compact"
                         (jcode-emacs-test-m3--buffer-text session))))))
          ;; select-model: list_models -> models reply -> set_model.
          (cl-letf (((symbol-function 'completing-read)
                     (lambda (_prompt candidates &rest _rest)
                       (if (consp candidates)
                           "claude-opus-5"
                         (car candidates)))))
            (jcode-emacs-select-model session)
            (let ((req (jcode-emacs-test-m3--last-sent ctx "list_models")))
              (should req)
              (should (equal (gethash "session_id" req) "s-m3"))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" req) "models"
               (list (cons 'session_id "s-m3")
                     (cons 'models (vector "claude-opus-5" "gpt-5"))
                     (cons 'current "gpt-5")))
              (let ((set-req (jcode-emacs-test-m3--last-sent ctx "set_model")))
                (should set-req)
                (should (equal (gethash "model" set-req) "claude-opus-5"))
                (should (equal (gethash "session_id" set-req) "s-m3")))))
          ;; model_info event updates the header.
          (jcode-emacs-test-m3--route
           ctx "model_info" (list "provider" "anthropic"
                                  "model" "claude-opus-5"))
          (should (string-match-p "claude-opus-5"
                                  (jcode-emacs-input-header-line session)))
          ;; attach-image: base64 data rides on the next send_message once.
          (let ((pair (jcode-emacs-session-attach-image session image-file)))
            (should (equal (car pair) "image/png"))
            (should (stringp (cdr pair)))
            (should (= (length (jcode-emacs--session-pending-images session)) 1))
            (jcode-emacs-session-send-message session "look at this")
            (let* ((req (jcode-emacs-test-m3--last-sent ctx "send_message"))
                   (images (gethash "images" req)))
              (should req)
              (should (equal (gethash "content" req) "look at this"))
              (should (= (length images) 1))
              (should (equal (car (car images)) "image/png"))
              (should (equal (car (cdr (car images))) (cdr pair)))
              (should-not (jcode-emacs--session-pending-images session))))
          ;; todo state -> inline insert and `jcode-emacs-todos' buffer.
          (jcode-emacs-test-m3--route
           ctx "todo_state"
           (list
            "state"
            (jcode-emacs-test-m3--ht
             "todos" (list (jcode-emacs-test-m3--ht
                            "id" "t9" "content" "Inline task"
                            "status" "pending" "priority" "high"))
             "plan" (jcode-emacs-test-m3--ht "title" "Plan title"))))
          (let ((before (jcode-emacs-test-m3--buffer-text session)))
            (jcode-emacs-insert-todos session)
            (let ((after (jcode-emacs-test-m3--buffer-text session)))
              (should (> (length after) (length before)))
              (should (string-match-p "Inline task" after))
              (should (string-match-p "Plan title" after))))
          ;; `jcode-emacs-todos' on a fresh session requests get_todo_state.
          (let ((fresh (jcode-emacs-test--new-session-ctx "s-m3-todo")))
            (unwind-protect
                (let ((fsession (jcode-emacs-test--ctx-session fresh)))
                  (jcode-emacs-todos fsession)
                  (let ((req (jcode-emacs-test-m3--last-sent
                              fresh "get_todo_state")))
                    (should req)
                    (jcode-emacs-test-m3--feed-reply
                     fresh (gethash "id" req) "todo_state"
                     (list
                      (cons 'session_id "s-m3-todo")
                      (cons 'state
                            (jcode-emacs-test-m3--alist
                             "todos"
                             (vector
                              (jcode-emacs-test-m3--alist
                               "id" "tf" "content" "Fetched task"
                               "status" "pending" "priority" "high"))
                             "plan" (jcode-emacs-test-m3--alist
                                     "title" "Fetched plan")))))
                    (let ((text (with-current-buffer (get-buffer "*jcode-todos*")
                                  (buffer-string))))
                      (should (string-match-p "Fetched task" text))
                      (should (string-match-p "Fetched plan" text)))))
              (jcode-emacs-test--cleanup fresh))))
      (delete-file image-file)
      (when (get-buffer "*jcode-todos*") (kill-buffer "*jcode-todos*"))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-session-lifecycle-requests ()
  "create/fork/transfer/archive/restore/rename and session_renamed."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx))
              (conn (jcode-emacs-test--ctx-conn ctx)))
          ;; create_session carries working_dir; attached reply opens buffer.
          (jcode-emacs-new-session conn "/tmp/workdir")
          (let ((req (jcode-emacs-test-m3--last-sent ctx "create_session")))
            (should req)
            (should (equal (gethash "working_dir" req) "/tmp/workdir/"))
            ;; Single-session model: creating new1 closed the old ctx session.
            (should-not (jcode-emacs-session-get "s-m3"))
            (should-not (buffer-live-p (jcode-emacs--session-buffer session)))
            (let ((before (length (jcode-emacs-test-m3--sent ctx "get_history"))))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" req) "attached"
               (list (cons 'session
                           (jcode-emacs-test-m3--info-alist
                            "session_id" "new1" "title" "New session"
                            "working_dir" "/tmp/workdir" "status" "idle"
                            "saved" :false "archived" :false))))
              (let ((created (jcode-emacs-session-get "new1")))
                (should created)
                (should (buffer-live-p (jcode-emacs--session-buffer created)))
                (should (equal (jcode-emacs--session-display-title created)
                               "New session"))
                (should (= (length (jcode-emacs-test-m3--sent ctx "get_history"))
                           (1+ before))))))
          ;; fork_session -> session_forked replaces new1 with fork1.
          (let ((orig-buf (jcode-emacs--session-buffer
                           (jcode-emacs-session-get "new1"))))
            (jcode-emacs-fork-session conn "new1")
            (let ((req (jcode-emacs-test-m3--last-sent ctx "fork_session")))
              (should req)
              (should (equal (gethash "session_id" req) "new1"))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" req) "session_forked"
               (list (cons 'session
                           (jcode-emacs-test-m3--info-alist
                            "session_id" "fork1" "title" "Fork"
                            "working_dir" "/tmp/workdir" "status" "idle"
                            "saved" :false "archived" :false))))
              (let ((forked (jcode-emacs-session-get "fork1")))
                (should forked)
                (should (buffer-live-p (jcode-emacs--session-buffer forked)))
                (should-not (jcode-emacs-session-get "new1"))
                (should-not (buffer-live-p orig-buf))
                (should-not (eq (jcode-emacs--session-buffer forked) orig-buf)))))
          ;; transfer_session request variant.
          (jcode-emacs-transfer-session conn "fork1")
          (should (jcode-emacs-test-m3--last-sent ctx "transfer_session"))
          ;; archive / restore / rename request shapes and Ok replies.
          (let ((forked (jcode-emacs-session-get "fork1")))
            (jcode-emacs-archive-session conn "fork1")
          (let ((req (jcode-emacs-test-m3--last-sent ctx "archive_session")))
            (should req)
            (should (equal (gethash "session_id" req) "fork1"))
            (jcode-emacs-test-m3--feed-reply
             ctx (gethash "id" req) "ok" nil)
            (should (jcode-emacs--session-archived forked)))
          (jcode-emacs-restore-session conn "fork1")
          (let ((req (jcode-emacs-test-m3--last-sent ctx "restore_session")))
            (should req)
            (jcode-emacs-test-m3--feed-reply
             ctx (gethash "id" req) "ok" nil)
            (should-not (jcode-emacs--session-archived forked)))
          (jcode-emacs-rename-session conn "fork1" "Renamed Chat")
          (let ((req (jcode-emacs-test-m3--last-sent ctx "rename_session")))
            (should req)
            (should (equal (gethash "title" req) "Renamed Chat")))
          ;; session_renamed updates title, buffer name and header line.
          (jcode-emacs-test--feed-text
           ctx
           (concat (json-encode
                    (list (cons 'v 1) (cons 'ev "session_renamed")
                          (cons 'session_id "fork1")
                          (cons 'title "Renamed Chat")
                          (cons 'display_title "Renamed Chat")))
                   "\n"))
          (jcode-emacs-session-flush forked)
          (should (equal (jcode-emacs--session-display-title forked)
                         "Renamed Chat"))
          (should (string-match-p "Renamed Chat"
                                  (buffer-name (jcode-emacs--session-buffer forked))))
          (should (string-match-p "Renamed Chat"
                                  (jcode-emacs-session-header-line forked)))))
      (dolist (id '("new1" "fork1"))
        (jcode-emacs-test-m3--cleanup-session id))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m3-kill-buffer-stops-spinner ()
  "Killing the transcript buffer stops the spinner timer; tick is harmless."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3-kill")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-m3--event
           ctx "tool_start" '((call_id . "c1") (name . "read")))
          (jcode-emacs-session-flush session)
          (should (jcode-emacs--session-tool-spinner-timer session))
          (kill-buffer (jcode-emacs--session-buffer session))
          (should-not (jcode-emacs--session-buffer session))
          (should-not (jcode-emacs--session-tool-spinner-timer session))
          ;; A late tick or header update against the detached session is a no-op.
          (let ((card (gethash "c1" (jcode-emacs--session-tools session))))
            (should card)
            (jcode-emacs-tools--spinner-tick session)
            (should-not (jcode-emacs--session-tool-spinner-timer session))
            (jcode-emacs-tools--update-header session card)))
      (jcode-emacs-test--cleanup ctx)))
  ;; Unregistering also stops a running spinner timer.
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m3-unreg")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-m3--event
           ctx "tool_start" '((call_id . "c1") (name . "read")))
          (jcode-emacs-session-flush session)
          (should (jcode-emacs--session-tool-spinner-timer session))
          (jcode-emacs-session-unregister session)
          (should-not (jcode-emacs--session-tool-spinner-timer session)))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-m3)

;;; jcode-emacs-test-m3.el ends here
