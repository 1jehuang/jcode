;;; jcode-emacs-test-ui.el --- input area visibility and entry ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Regression coverage for #8: interactive session display shows both
;; transcript and input buffers with focus in the input buffer,
;; `jcode-emacs-focus-input' jumps there (and is bound under C-c j),
;; and interactive `M-x jcode-emacs' reaches the picker/new-session UI.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-ui--write-bridge (sessions)
  "Write a fake bridge returning SESSIONS (a list of SessionInfo alists)."
  (let* ((file (make-temp-file "jcode-fake-ui-" nil ".py"))
         (sessions-json (json-encode (or sessions [])))
         (sessions-literal (json-encode sessions-json)))
    (with-temp-file file
      (insert
       "#!/usr/bin/env python3\n"
       "import sys, json\n"
       "SESSIONS = json.loads(" sessions-literal ")\n"
       "attached = None\n"
       "def send(obj, rid=None):\n"
       "    obj.setdefault('v', 1)\n"
       "    if rid is not None:\n"
       "        obj.setdefault('reply_to', rid)\n"
       "    sys.stdout.write(json.dumps(obj) + '\\n')\n"
       "    sys.stdout.flush()\n"
       "for line in sys.stdin:\n"
       "    line = line.strip()\n"
       "    if not line:\n"
       "        continue\n"
       "    try:\n"
       "        f = json.loads(line)\n"
       "    except Exception:\n"
       "        continue\n"
       "    req = f.get('req')\n"
       "    rid = f.get('id')\n"
       "    if req == 'hello':\n"
       "        send({'ev': 'hello_ok', 'version': 1, 'server': 'jcode/fake-ui',\n"
       "              'capabilities': ['sessions', 'streaming', 'text_framing',\n"
       "                               'session_connections']}, rid)\n"
       "    elif req == 'list_sessions':\n"
       "        send({'ev': 'sessions', 'sessions': SESSIONS}, rid)\n"
       "    elif req == 'attach_session':\n"
       "        attached = f.get('session_id')\n"
       "        info = next((s for s in SESSIONS if s.get('session_id') == attached),\n"
       "                    {'session_id': attached, 'title': attached, 'working_dir': '/tmp',\n"
       "                     'status': 'idle', 'saved': False, 'archived': False})\n"
       "        send({'ev': 'attached', 'session': info}, rid)\n"
       "    elif req == 'create_session':\n"
       "        attached = 'new-1'\n"
       "        send({'ev': 'attached', 'session': {\n"
       "            'session_id': attached, 'title': 'New',\n"
       "            'working_dir': f.get('working_dir') or '/tmp',\n"
       "            'status': 'idle', 'saved': False, 'archived': False}}, rid)\n"
       "    elif req == 'get_history':\n"
       "        send({'ev': 'history', 'session_id': attached, 'messages': []}, rid)\n"
       "    elif req == 'detach_session':\n"
       "        send({'ev': 'ok'}, rid)\n"
       "        attached = None\n"
       "    else:\n"
       "        send({'ev': 'ok'}, rid)\n"))
    (set-file-modes file #o755)
    file))

(defun jcode-emacs-test-ui--session-info (id title)
  "Build a SessionInfo alist for ID and TITLE."
  `((session_id . ,id)
    (title . ,title)
    (working_dir . "/tmp")
    (status . "idle")
    (saved . :json-false)
    (archived . :json-false)))

(defun jcode-emacs-test-ui--cleanup (script config)
  "Stop bridge, kill sessions/buffers, delete SCRIPT and restore CONFIG."
  (when jcode-emacs--connection
    (ignore-errors (jcode-emacs-transport-stop jcode-emacs--connection)))
  (setq jcode-emacs--connection nil)
  (dolist (session (copy-sequence (jcode-emacs-session-list)))
    (let ((buf (jcode-emacs--session-buffer session)))
      (when (buffer-live-p buf)
        (ignore-errors (kill-buffer buf))))
    (jcode-emacs-session-unregister session))
  (when (and script (file-exists-p script))
    (ignore-errors (delete-file script)))
  (when config
    (set-window-configuration config)))

(ert-deftest jcode-emacs-test-ui-show-displays-input-below ()
  "Interactive show displays transcript above input, focused on input."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-ui-show"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (let ((chat-win (get-buffer-window chat))
                (input-win (get-buffer-window input)))
            (should chat-win)
            (should input-win)
            (should-not (eq chat-win input-win))
            (should (eq (window-buffer chat-win) chat))
            (should (eq (window-buffer input-win) input))
            (should (eq (selected-window) input-win))
            (should (eq (window-buffer (selected-window)) input))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-ui-focus-input-command-and-key ()
  "`jcode-emacs-focus-input' selects the input buffer, and C-c j e is bound."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-ui-focus"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (set-window-buffer (selected-window) chat)
          (set-buffer chat)
          (should (eq (window-buffer (selected-window)) chat))
          (with-current-buffer chat
            (should (eq (key-binding (kbd "C-c j e"))
                        'jcode-emacs-focus-input)))
          (call-interactively #'jcode-emacs-focus-input)
          (should (eq (window-buffer (selected-window)) input))
          (with-current-buffer input
            (should (eq major-mode 'jcode-emacs-input-mode))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-ui-entry-interactive-existing-sessions ()
  "Interactive M-x jcode-emacs with sessions shows picker and attaches."
  (let* ((script (jcode-emacs-test-ui--write-bridge
                  (list (jcode-emacs-test-ui--session-info "s-a" "A"))))
         (jcode-emacs-jcode-command script)
         (jcode-emacs--connection nil)
         (jcode-emacs--last-status nil)
         (jcode-emacs-sessions--cache nil)
         (config (current-window-configuration))
         (picked nil))
    (unwind-protect
        (let ((noninteractive nil))
          (cl-letf (((symbol-function 'completing-read)
                     (lambda (_prompt collection &rest _)
                       (setq picked t)
                       (car (car collection)))))
            (call-interactively #'jcode-emacs)
            (should (jcode-emacs-test--wait-until
                     (lambda ()
                       (let* ((session (jcode-emacs-session-get "s-a"))
                              (input (and session
                                          (jcode-emacs--session-input-buffer session))))
                         (and session
                              (buffer-live-p input)
                              (eq (window-buffer (selected-window)) input))))
                     5)))
          (should picked)
          (let* ((session (jcode-emacs-session-get "s-a"))
                 (chat (jcode-emacs--session-buffer session))
                 (input (jcode-emacs--session-input-buffer session)))
            (should (buffer-live-p chat))
            (should (buffer-live-p input))
            (should (get-buffer-window chat))
            (should (get-buffer-window input))
            (should (eq (window-buffer (selected-window)) input))))
      (jcode-emacs-test-ui--cleanup script config))))

(ert-deftest jcode-emacs-test-ui-entry-interactive-no-sessions-creates ()
  "Interactive M-x jcode-emacs with no sessions creates a new session."
  (let* ((script (jcode-emacs-test-ui--write-bridge nil))
         (jcode-emacs-jcode-command script)
         (jcode-emacs--connection nil)
         (jcode-emacs--last-status nil)
         (jcode-emacs-sessions--cache nil)
         (config (current-window-configuration))
         (picked nil))
    (unwind-protect
        (let ((noninteractive nil))
          (cl-letf (((symbol-function 'completing-read)
                     (lambda (&rest _)
                       (setq picked t)
                       "")))
            (call-interactively #'jcode-emacs))
          (should (jcode-emacs-test--wait-until
                   (lambda ()
                     (let* ((session (jcode-emacs-session-get "new-1"))
                            (input (and session
                                        (jcode-emacs--session-input-buffer session))))
                       (and session
                            (buffer-live-p input)
                            (eq (window-buffer (selected-window)) input))))
                   5))
          (should-not picked)
          (let* ((session (jcode-emacs-session-get "new-1"))
                 (chat (jcode-emacs--session-buffer session))
                 (input (jcode-emacs--session-input-buffer session)))
            (should (jcode-emacs--session-created-by-client session))
            (should (buffer-live-p chat))
            (should (buffer-live-p input))
            (should (get-buffer-window chat))
            (should (get-buffer-window input))
            (should (eq (window-buffer (selected-window)) input))))
      (jcode-emacs-test-ui--cleanup script config))))

(ert-deftest jcode-emacs-test-ui-show-repeated-reuses-windows ()
  "Showing the same session twice does not duplicate input windows."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-ui-repeat"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (let ((initial-count (length (window-list))))
            (jcode-emacs-sessions-show session)
            (should (= (length (window-list)) initial-count))
            (should (= (length
                        (cl-remove-if-not
                         (lambda (win) (eq (window-buffer win) input))
                         (window-list)))
                       1)))
          (should (get-buffer-window chat))
          (should (get-buffer-window input))
          (should (eq (window-buffer (selected-window)) input)))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-ui-show-three-sessions-25x80 ()
  "Showing three sessions in a 25x80 frame keeps two windows and no error."
  (let* ((frame (selected-frame))
         (height (frame-height frame))
         (width (frame-width frame))
         (ctxs (list (jcode-emacs-test--new-session-ctx "s-ui-three-a")
                     (jcode-emacs-test--new-session-ctx "s-ui-three-b")
                     (jcode-emacs-test--new-session-ctx "s-ui-three-c")))
         (sessions (mapcar #'jcode-emacs-test--ctx-session ctxs))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (ignore-errors (set-frame-width frame 80))
          (ignore-errors (set-frame-height frame 25))
          (delete-other-windows)
          (dolist (session sessions)
            (should-not (condition-case err
                            (progn (jcode-emacs-sessions-show session) nil)
                          (error err))))
          (let* ((last (car (last sessions)))
                 (chat (jcode-emacs--session-buffer last))
                 (input (jcode-emacs--session-input-buffer last)))
            (should (= (length (window-list)) 2))
            (should (get-buffer-window chat))
            (should (get-buffer-window input))
            (should (eq (window-buffer (selected-window)) input))))
      (set-window-configuration config)
      (ignore-errors (set-frame-width frame width))
      (ignore-errors (set-frame-height frame height))
      (dolist (ctx ctxs)
        (jcode-emacs-test--cleanup ctx)))))

(ert-deftest jcode-emacs-test-ui-show-small-frame-no-error ()
  "Showing a session in a 10-line frame does not signal and shows input."
  (let* ((frame (selected-frame))
         (height (frame-height frame))
         (width (frame-width frame))
         (ctx (jcode-emacs-test--new-session-ctx "s-ui-small"))
         (session (jcode-emacs-test--ctx-session ctx))
         (input (jcode-emacs--session-input-buffer session))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (ignore-errors (set-frame-width frame 80))
          (ignore-errors (set-frame-height frame 10))
          (delete-other-windows)
          (should-not (condition-case err
                          (progn (jcode-emacs-sessions-show session) nil)
                        (error err)))
          (should (get-buffer-window input))
          (should (eq (window-buffer (selected-window)) input)))
      (set-window-configuration config)
      (ignore-errors (set-frame-width frame width))
      (ignore-errors (set-frame-height frame height))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-ui)

;;; jcode-emacs-test-ui.el ends here
