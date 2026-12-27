;;; jcode-emacs-test-m4.el --- M4 polish/lifecycle regression tests -*- lexical-binding: t; -*-

;;; Commentary:

;; M4 acceptance coverage: socket mode failure/connect without the jcode
;; binary, reconnect backoff, per-session connections across two live
;; sessions, kill-buffer resource cleanup, keymap etiquette, buffer
;; naming, display-title handling and single-prefix error messages.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-m4--write-multisession-bridge ()
  "Write a fake `jcode api-bridge --stdio' Python shim.
Each process is one connection; it tracks its attached session and
rejects `send_message' for a different session like the real bridge."
  (let ((file (make-temp-file "jcode-fake-multi-" nil ".py")))
    (with-temp-file file
      (insert
       "#!/usr/bin/env python3\n"
       "import sys, json\n"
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
       "        send({'ev': 'hello_ok', 'version': 1, 'server': 'jcode/fake-multi',\n"
       "              'capabilities': ['sessions', 'streaming', 'text_framing',\n"
       "                               'session_connections']}, rid)\n"
       "    elif req == 'attach_session':\n"
       "        attached = f.get('session_id')\n"
       "        send({'ev': 'attached', 'session': {\n"
       "            'session_id': attached, 'title': attached, 'working_dir': '/tmp',\n"
       "            'status': 'idle', 'saved': False, 'archived': False}}, rid)\n"
       "    elif req == 'create_session':\n"
       "        attached = 'new-%d' % (id(f) % 100000)\n"
       "        send({'ev': 'attached', 'session': {\n"
       "            'session_id': attached, 'title': attached,\n"
       "            'working_dir': f.get('working_dir') or '/tmp',\n"
       "            'status': 'idle', 'saved': False, 'archived': False}}, rid)\n"
       "    elif req == 'get_history':\n"
       "        send({'ev': 'history', 'session_id': attached, 'messages': []}, rid)\n"
       "    elif req == 'send_message':\n"
       "        if attached != f.get('session_id'):\n"
       "            send({'ev': 'error',\n"
       "                  'message': 'this connection is attached to %s, not %s; attach to it first or use another connection' % (attached, f.get('session_id'))}, rid)\n"
       "        else:\n"
       "            send({'ev': 'ok'}, rid)\n"
       "    elif req == 'detach_session':\n"
       "        send({'ev': 'ok'}, rid)\n"
       "        attached = None\n"
       "    elif req == 'list_sessions':\n"
       "        send({'ev': 'sessions', 'sessions': [\n"
       "            {'session_id': 's-a', 'title': 'A', 'working_dir': '/tmp', 'status': 'idle', 'saved': False, 'archived': False},\n"
       "            {'session_id': 's-b', 'title': 'B', 'working_dir': '/tmp', 'status': 'idle', 'saved': False, 'archived': False}]}, rid)\n"
       "    else:\n"
       "        send({'ev': 'ok'}, rid)\n"))
    (set-file-modes file #o755)
    file))

(defun jcode-emacs-test-m4--cleanup-session (id)
  "Kill any live buffers and unregister session ID."
  (let ((session (jcode-emacs-session-get id)))
    (when session
      (let ((buf (jcode-emacs--session-buffer session))
            (input (jcode-emacs--session-input-buffer session)))
        (when (buffer-live-p buf) (kill-buffer buf))
        (when (buffer-live-p input) (kill-buffer input)))
      (jcode-emacs-session-unregister session))))

(defun jcode-emacs-test-m4--reply (ctx reply-to ev fields)
  "Feed a JSON reply frame for REPLY-TO with EV and FIELDS into CTX."
  (let ((frame (append (list (cons 'v 1)
                             (cons 'reply_to reply-to)
                             (cons 'ev ev))
                       fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))))

(defun jcode-emacs-test-m4--session-info (id title)
  "Build a session info alist for ID/TITLE."
  (list (cons 'session_id id)
        (cons 'title title)
        (cons 'working_dir "/tmp")
        (cons 'status "idle")
        (cons 'saved :json-false)
        (cons 'archived :json-false)))

(ert-deftest jcode-emacs-test-m4-socket-failure-falls-disconnected ()
  "A failed socket connect leaves `disconnected' with a readable reason."
  (let* ((dir (make-temp-file "/tmp/jc-sock-fail-" t))
         (path (expand-file-name "missing.sock" dir))
         (saved (getenv "JCODE_API_SOCKET"))
         (conn (jcode-emacs--connection-create
                :transport 'socket :status 'connecting)))
    (unwind-protect
        (progn
          (setenv "JCODE_API_SOCKET" path)
          (should-not (jcode-emacs-transport-start conn))
          (should (eq (jcode-emacs--connection-status conn) 'disconnected))
          (should (string-match-p "API socket connection failed" 
                                  (jcode-emacs--connection-last-error conn)))
          (should (string-match-p "not found"
                                  (jcode-emacs--connection-last-error conn))))
      (setenv "JCODE_API_SOCKET" saved)
      (delete-directory dir t))))

(ert-deftest jcode-emacs-test-m4-socket-connects-without-jcode-binary ()
  "Pure socket mode connects with no jcode executable on PATH."
  (let* ((dir (make-temp-file "/tmp/jc-sock-ok-" t))
         (path (expand-file-name "s.sock" dir))
         (saved (getenv "JCODE_API_SOCKET"))
         (jcode-emacs-transport 'socket)
         (jcode-emacs-jcode-command "/nonexistent/jcode-binary")
         (jcode-emacs--connection nil)
         (server nil)
         (buf (generate-new-buffer " *m4-socket-bootstrap*")))
    (unwind-protect
        (progn
          (setenv "JCODE_API_SOCKET" path)
          (setq server
                (make-network-process
                 :name "jcode-m4-fake-socket"
                 :family 'local
                 :service path
                 :server t
                 :noquery t
                 :coding 'utf-8-unix
                 :filter
                 (lambda (proc chunk)
                   (when (string-match "\"id\":\\([0-9]+\\)" chunk)
                     (process-send-string
                      proc
                      (format (concat "{\"v\":1,\"reply_to\":%s,\"ev\":\"hello_ok\","
                                      "\"version\":1,\"server\":\"jcode/fake-socket\","
                                      "\"capabilities\":[\"sessions\"]}\n")
                              (match-string 1 chunk)))))))
          (with-current-buffer buf
            (let ((conn (jcode-emacs)))
              (should conn)
              (should (jcode-emacs-test--wait-until
                       (lambda ()
                         (eq (jcode-emacs--connection-status conn) 'ready))
                       5))
              (should (equal (jcode-emacs--connection-server-version conn)
                             "jcode/fake-socket"))))
          (kill-buffer buf)
          (setq buf nil))
      (when (and (processp server) (process-live-p server))
        (ignore-errors (delete-process server)))
      (when (buffer-live-p buf) (kill-buffer buf))
      (setenv "JCODE_API_SOCKET" saved)
      (ignore-errors (delete-file path))
      (ignore-errors (delete-directory dir))
      (setq jcode-emacs--connection nil))))

(ert-deftest jcode-emacs-test-m4-reconnect-backoff-and-recovery ()
  "Disconnect retries with bounded backoff and resets attempts on hello_ok."
  ;; Backoff is exponential up to the cap.
  (let ((jcode-emacs-reconnect-initial-delay 0.1)
        (jcode-emacs-reconnect-backoff-factor 2.0)
        (jcode-emacs-reconnect-max-delay 5.0))
    (should (= (jcode-emacs-transport--reconnect-delay 0) 0.1))
    (should (= (jcode-emacs-transport--reconnect-delay 1) 0.2))
    (should (= (jcode-emacs-transport--reconnect-delay 2) 0.4))
    (should (= (jcode-emacs-transport--reconnect-delay 10) 5.0)))
  (let* ((conn (jcode-emacs--connection-create
                :status 'ready
                :send-function (lambda (_payload) nil)))
         (jcode-emacs-reconnect-initial-delay 0.01)
         (jcode-emacs-reconnect-max-attempts 3)
         (starts 0)
         (attempt-seen nil))
    (cl-letf (((symbol-function 'jcode-emacs-transport-start)
               (lambda (c)
                 (setq starts (1+ starts)
                       attempt-seen (jcode-emacs--connection-reconnect-attempts c))
                 (setf (jcode-emacs--connection-status c) 'connecting)
                 t))
              ((symbol-function 'jcode-emacs-protocol-hello)
               (lambda (c callback &optional _timeout)
                 (setf (jcode-emacs--connection-status c) 'ready)
                 (let ((frame (make-hash-table :test 'equal)))
                   (puthash "ev" "hello_ok" frame)
                   (when callback (funcall callback frame)))
                 1)))
      (setf (jcode-emacs--connection-status conn) 'disconnected)
      (jcode-emacs-transport--schedule-reconnect conn)
      (should (timerp (jcode-emacs--connection-reconnect-timer conn)))
      (should (jcode-emacs-test--wait-until
               (lambda () (= starts 1)) 2))
      (should (= attempt-seen 1))
      ;; Successful hello_ok resets attempts to 0 (exposed count cleared).
      (should (= (jcode-emacs--connection-reconnect-attempts conn) 0))
      (should (eq (jcode-emacs--connection-status conn) 'ready)))
    ;; Exhausted retries stop scheduling and record the attempt count.
    (let ((jcode-emacs-reconnect-max-attempts 2)
          (jcode-emacs-reconnect-initial-delay 0.01)
          (starts 0))
      (cl-letf (((symbol-function 'jcode-emacs-transport-start)
                 (lambda (_c) (setq starts (1+ starts)) nil))
                ((symbol-function 'jcode-emacs-protocol-hello)
                 (lambda (&rest _args) 1)))
        (let ((conn2 (jcode-emacs--connection-create :status 'disconnected)))
          (jcode-emacs-transport--schedule-reconnect conn2)
          (should (jcode-emacs-test--wait-until
                   (lambda () (and (= starts 2)
                                   (null (jcode-emacs--connection-reconnect-timer conn2))))
                   2))
          (should (= (jcode-emacs--connection-reconnect-attempts conn2) 2))
          (should (string-match-p "reconnect failed after 2 attempts"
                                  (jcode-emacs--connection-last-error conn2))))))))

(ert-deftest jcode-emacs-test-m4-per-session-connections ()
  "Two sessions attach on separate connections; kill one leaves the other usable."
  (skip-unless (executable-find "python3"))
  (let* ((script (jcode-emacs-test-m4--write-multisession-bridge))
         (jcode-emacs-jcode-command script)
         (jcode-emacs-transport 'stdio)
         (jcode-emacs--connection nil)
         (bootstrap (generate-new-buffer " *m4-bootstrap*"))
         (conn nil))
    (unwind-protect
        (progn
          (with-current-buffer bootstrap
            (setq conn (jcode-emacs)))
          (should (jcode-emacs-test--wait-until
                   (lambda () (eq (jcode-emacs--connection-status conn) 'ready))
                   5))
          ;; First attach reuses the unbound bootstrap connection.
          (jcode-emacs-sessions-attach conn "s-a")
          (should (jcode-emacs-test--wait-until
                   (lambda () (jcode-emacs-session-get "s-a")) 5))
          (let ((sa (jcode-emacs-session-get "s-a")))
            (should sa)
            (should (eq (jcode-emacs--session-connection sa) conn))
            ;; Attaching B must NOT reuse A's attached connection.
            (jcode-emacs-sessions-attach conn "s-b")
            (should (jcode-emacs-test--wait-until
                     (lambda () (jcode-emacs-session-get "s-b")) 5))
            (let* ((sb (jcode-emacs-session-get "s-b"))
                   (ca (jcode-emacs--session-connection sa))
                   (cb (jcode-emacs--session-connection sb)))
              (should sb)
              (should ca)
              (should cb)
              (should-not (eq ca cb))
              ;; Both sessions send successfully on their own connection.
              (jcode-emacs-session-send-message sa "hello from A")
              (jcode-emacs-session-send-message sb "hello from B")
              (should (jcode-emacs-test--wait-until
                       (lambda ()
                         (and (null (string-match-p
                                     "send error"
                                     (jcode-emacs-test--buffer-string sa)))
                              (null (string-match-p
                                     "send error"
                                     (jcode-emacs-test--buffer-string sb)))))
                       2))
              ;; Killing A's buffer detaches/unregisters it and stops its process.
              (let ((buf-a (jcode-emacs--session-buffer sa)))
                (kill-buffer buf-a)
                (should-not (jcode-emacs-session-get "s-a"))
                (should-not (jcode-emacs--session-buffer sa))
                (should-not (and (jcode-emacs--connection-process ca)
                                 (process-live-p (jcode-emacs--connection-process ca)))))
              ;; B's connection and buffer remain usable.
              (should (jcode-emacs-session-get "s-b"))
              (should (buffer-live-p (jcode-emacs--session-buffer sb)))
              (jcode-emacs-session-send-message sb "still works")
              (should (jcode-emacs-test--wait-until
                       (lambda ()
                         (null (string-match-p
                                "send error"
                                (jcode-emacs-test--buffer-string sb))))
                       2))
              (should (string-match-p "still works"
                                      (jcode-emacs-test--buffer-string sb))))))
      (when (jcode-emacs--connection-p conn)
        (ignore-errors (jcode-emacs-transport-stop conn)))
      (when (buffer-live-p bootstrap) (kill-buffer bootstrap))
      (jcode-emacs-test-m4--cleanup-session "s-a")
      (jcode-emacs-test-m4--cleanup-session "s-b")
      (ignore-errors (delete-file script))
      (setq jcode-emacs--connection nil))))

(ert-deftest jcode-emacs-test-m4-bootstrap-recovery-after-kill ()
  "Killing the bootstrap session clears the global conn; attach/picker/new-session recover."
  (skip-unless (executable-find "python3"))
  (let* ((script (jcode-emacs-test-m4--write-multisession-bridge))
         (jcode-emacs-jcode-command script)
         (jcode-emacs-transport 'stdio)
         (jcode-emacs--connection nil)
         (bootstrap (generate-new-buffer " *m4-recover-bootstrap*"))
         (conn nil))
    (unwind-protect
        (progn
          (with-current-buffer bootstrap
            (setq conn (jcode-emacs)))
          (should (jcode-emacs-test--wait-until
                   (lambda () (eq (jcode-emacs--connection-status conn) 'ready))
                   5))
          ;; Bootstrap -> attach A -> kill A buffer.
          (jcode-emacs-sessions-attach conn "s-a")
          (should (jcode-emacs-test--wait-until
                   (lambda () (jcode-emacs-session-get "s-a")) 5))
          (let ((sa (jcode-emacs-session-get "s-a")))
            (should (eq (jcode-emacs--session-connection sa) conn))
            (kill-buffer (jcode-emacs--session-buffer sa))
            (should-not (jcode-emacs-session-get "s-a")))
          ;; Global variable must no longer point at the dead connection.
          (should-not jcode-emacs--connection)
          (should-not (jcode-emacs--connection-process conn))
          ;; 1) Direct attach with nil source after kill creates a fresh conn.
          (jcode-emacs-sessions-attach nil "s-b")
          (should (jcode-emacs-test--wait-until
                   (lambda () (jcode-emacs-session-get "s-b")) 5))
          (let ((sb (jcode-emacs-session-get "s-b")))
            (should sb)
            (should (buffer-live-p (jcode-emacs--session-buffer sb)))
            (should-not (eq (jcode-emacs--session-connection sb) conn))
            (kill-buffer (jcode-emacs--session-buffer sb)))
          ;; 2) Picker after kill bootstraps a fresh connection and attaches.
          (let (chosen)
            (cl-letf (((symbol-function 'completing-read)
                       (lambda (_prompt candidates &rest _rest)
                         (let ((hit (cl-find-if
                                     (lambda (pair)
                                       (equal (gethash "session_id" (cdr pair))
                                              "s-b"))
                                     candidates)))
                           (setq chosen (and hit (car hit)))
                           chosen))))
              (jcode-emacs-session-picker)
              (should (jcode-emacs-test--wait-until (lambda () chosen) 5))
              (should (jcode-emacs-test--wait-until
                       (lambda () (jcode-emacs-session-get "s-b")) 5)))
          (let ((sb (jcode-emacs-session-get "s-b")))
            (should sb)
            (should (jcode-emacs-test--wait-until
                     (lambda ()
                       (eq (jcode-emacs--connection-status
                            (jcode-emacs--session-connection sb))
                           'ready))
                     5))
            (kill-buffer (jcode-emacs--session-buffer sb)))
          ;; 3) New session after kill creates a connection and a new buffer.
          (jcode-emacs-new-session nil "/tmp")
          (should (jcode-emacs-test--wait-until
                   (lambda ()
                     (cl-some (lambda (session)
                                (string-prefix-p "new-"
                                                 (or (jcode-emacs--session-id session)
                                                     "")))
                              (jcode-emacs-session-list)))
                   5))
          (let ((created (cl-find-if
                          (lambda (session)
                            (string-prefix-p "new-"
                                             (or (jcode-emacs--session-id session)
                                                 "")))
                          (jcode-emacs-session-list))))
            (should created)
            (should (buffer-live-p (jcode-emacs--session-buffer created))))))
      (when (jcode-emacs--connection-p conn)
        (ignore-errors (jcode-emacs-transport-stop conn)))
      (when (buffer-live-p bootstrap) (kill-buffer bootstrap))
      (dolist (session (copy-sequence (jcode-emacs-session-list)))
        (let ((buf (jcode-emacs--session-buffer session)))
          (when (buffer-live-p buf) (ignore-errors (kill-buffer buf)))))
      (ignore-errors (delete-file script))
      (setq jcode-emacs--connection nil))))

(ert-deftest jcode-emacs-test-m4-kill-buffer-cleans-all-resources ()
  "kill-buffer unregisters the session, sends detach_session and cancels timers."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-m4-kill")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (conn (jcode-emacs-test--ctx-conn ctx))
               (input (jcode-emacs--session-input-buffer session)))
          ;; Running tool starts spinner timer; queued event arms flush timer.
          (jcode-emacs-test--feed-text
           ctx (concat (json-encode
                        '((v . 1) (ev . "tool_start")
                          (session_id . "s-m4-kill")
                          (call_id . "c1") (name . "bash")))
                       "\n"))
          (jcode-emacs-session-flush session)
          (should (jcode-emacs--session-tool-spinner-timer session))
          ;; Arm a pending reconnect timer on the connection.
          (setf (jcode-emacs--connection-reconnect-timer conn)
                (run-with-timer 30 nil #'ignore))
          (should (timerp (jcode-emacs--connection-reconnect-timer conn)))
          ;; Queue an event then kill the transcript buffer before flush.
          (jcode-emacs-session-enqueue-event
           session "text_delta"
           (let ((h (make-hash-table :test 'equal)))
             (puthash "text" "late" h)
             h))
          (should (jcode-emacs--session-flush-timer session))
          (kill-buffer (jcode-emacs--session-buffer session))
          (should-not (jcode-emacs--session-buffer session))
          (should-not (jcode-emacs-session-get "s-m4-kill"))
          (should-not (jcode-emacs--session-flush-timer session))
          (should-not (jcode-emacs--session-tool-spinner-timer session))
          (should-not (jcode-emacs--connection-reconnect-timer conn))
          (should-not (buffer-live-p input))
          (should (memq (jcode-emacs--connection-status conn)
                        '(disconnected error)))
          ;; detach_session was sent for the session before stopping.
          (let ((frames (jcode-emacs-test--sent-frames-ctx ctx)))
            (should (cl-find-if
                     (lambda (f)
                       (and (equal (gethash "req" f) "detach_session")
                            (equal (gethash "session_id" f) "s-m4-kill")))
                     frames))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m4-archive-on-kill-option ()
  "archive-on-kill archives only sessions created by create_session, not attached ones."
  ;; 1) create_session flow marks created-by-client and archives on kill.
  (let ((jcode-emacs-archive-on-kill t))
    (let ((ctx (jcode-emacs-test--new-session-ctx "s-m4-arch-base")))
      (unwind-protect
          (let ((conn (jcode-emacs-test--ctx-conn ctx)))
            (jcode-emacs-sessions-create conn "/tmp")
            (let* ((frames (jcode-emacs-test--sent-frames-ctx ctx))
                   (req (car (last (cl-remove-if-not
                                    (lambda (f)
                                      (equal (gethash "req" f) "create_session"))
                                    frames)))))
              (should req)
              (jcode-emacs-test-m4--reply
               ctx (gethash "id" req) "attached"
               (list (cons 'session (jcode-emacs-test-m4--session-info
                                     "created-1" "Created")))))
            (let ((created (jcode-emacs-session-get "created-1")))
              (should created)
              (should (jcode-emacs--session-created-by-client created))
              (kill-buffer (jcode-emacs--session-buffer created))
              (let ((after (jcode-emacs-test--sent-frames-ctx ctx)))
                (should (cl-find-if
                         (lambda (f)
                           (and (equal (gethash "req" f) "archive_session")
                                (equal (gethash "session_id" f) "created-1")))
                         after))
                (should (cl-find-if
                         (lambda (f)
                           (and (equal (gethash "req" f) "detach_session")
                                (equal (gethash "session_id" f) "created-1")))
                         after)))))
        (jcode-emacs-test--cleanup ctx))))
  ;; 2) attach_session of an existing session leaves the flag nil and
  ;; must NOT send archive_session on kill.
  (let ((jcode-emacs-archive-on-kill t))
    (let ((ctx (jcode-emacs-test--new-session-ctx "s-m4-attach-base")))
      (unwind-protect
          (let ((conn (jcode-emacs-test--ctx-conn ctx)))
            (jcode-emacs-sessions-attach conn "existing-1")
            (let* ((frames (jcode-emacs-test--sent-frames-ctx ctx))
                   (req (car (last (cl-remove-if-not
                                    (lambda (f)
                                      (equal (gethash "req" f) "attach_session"))
                                    frames)))))
              (should req)
              (jcode-emacs-test-m4--reply
               ctx (gethash "id" req) "attached"
               (list (cons 'session (jcode-emacs-test-m4--session-info
                                     "existing-1" "Existing")))))
            (let ((existing (jcode-emacs-session-get "existing-1")))
              (should existing)
              (should-not (jcode-emacs--session-created-by-client existing))
              (kill-buffer (jcode-emacs--session-buffer existing))
              (let ((after (jcode-emacs-test--sent-frames-ctx ctx)))
                (should-not (cl-find-if
                             (lambda (f)
                               (and (equal (gethash "req" f) "archive_session")
                                    (equal (gethash "session_id" f) "existing-1")))
                             after)))))
        (jcode-emacs-test--cleanup ctx))))
  ;; 3) Default nil never archives even a create_session-created session.
  (let ((jcode-emacs-archive-on-kill nil))
    (let ((ctx (jcode-emacs-test--new-session-ctx "s-m4-noarch")))
      (unwind-protect
          (let ((conn (jcode-emacs-test--ctx-conn ctx)))
            (jcode-emacs-sessions-create conn "/tmp")
            (let* ((frames (jcode-emacs-test--sent-frames-ctx ctx))
                   (req (car (last (cl-remove-if-not
                                    (lambda (f)
                                      (equal (gethash "req" f) "create_session"))
                                    frames)))))
              (should req)
              (jcode-emacs-test-m4--reply
               ctx (gethash "id" req) "attached"
               (list (cons 'session (jcode-emacs-test-m4--session-info
                                     "created-2" "Created2")))))
            (let ((created (jcode-emacs-session-get "created-2")))
              (should created)
              (should (jcode-emacs--session-created-by-client created))
              (kill-buffer (jcode-emacs--session-buffer created))
              (should-not (cl-find-if
                           (lambda (f)
                             (equal (gethash "req" f) "archive_session"))
                           (jcode-emacs-test--sent-frames-ctx ctx)))))
        (jcode-emacs-test--cleanup ctx)))))

(ert-deftest jcode-emacs-test-m4-prefix-does-not-steal-global-binding ()
  "require/install never overwrites a user's global C-c j binding."
  (let* ((user-fn (lambda () (interactive) :user))
         (saved (lookup-key global-map (kbd "C-c j"))))
    (unwind-protect
        (progn
          (define-key global-map (kbd "C-c j") user-fn)
          (load (expand-file-name "lisp/jcode-emacs-commands.el"
                                  (file-name-directory
                                   (or load-file-name buffer-file-name "")))
                nil t)
          (should (eq (lookup-key global-map (kbd "C-c j")) user-fn))
          (let ((jcode-emacs-prefix "C-c k"))
            (jcode-emacs-install-keybindings)
            (should (eq (lookup-key global-map (kbd "C-c j")) user-fn))
            (should-not (lookup-key global-map (kbd "C-c k")))))
      (define-key global-map (kbd "C-c j") (and saved saved))
      (let ((jcode-emacs-prefix "C-c j"))
        (jcode-emacs-install-keybindings)))))

(ert-deftest jcode-emacs-test-m4-buffer-name-and-display-title ()
  "Buffer names follow *jcode: <title> (<short-id>)*; display_title is ignored."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "abcdef1234567890"))
         (session (jcode-emacs-test--ctx-session ctx)))
    (unwind-protect
        (progn
          (should (equal (jcode-emacs-chat-mode--buffer-name session)
                         "*jcode: 未命名 (abcdef12)*"))
          (let ((info (make-hash-table :test 'equal)))
            (puthash "session_id" "abcdef1234567890" info)
            (puthash "title" "My Chat" info)
            (puthash "working_dir" "/work" info)
            (puthash "display_title" "WRONG" info)
            (puthash "saved" :false info)
            (puthash "archived" :false info)
            (jcode-emacs-sessions-apply-info session info)
            (should (equal (jcode-emacs--session-display-title session) "My Chat"))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (should (equal (buffer-name) "*jcode: My Chat (abcdef12)*"))))
          ;; Snapshot rename updates the buffer name with the same format.
          (let ((info2 (make-hash-table :test 'equal)))
            (puthash "session_id" "abcdef1234567890" info2)
            (puthash "title" "" info2)
            (puthash "working_dir" "/tmp/proj" info2)
            (jcode-emacs-sessions-apply-info session info2)
            (should (equal (jcode-emacs--session-display-title session)
                           "/tmp/proj"))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (should (equal (buffer-name)
                             "*jcode: /tmp/proj (abcdef12)*")))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-m4-single-error-prefix ()
  "Status errors never duplicate jcode/error prefixes."
  (let ((conn (jcode-emacs--connection-create :status 'error)))
    (dolist (raw '("jcode: error: boom"
                   "jcode-emacs: jcode: error: boom"
                   "error: jcode-emacs: boom"))
      (setf (jcode-emacs--connection-last-error conn) raw)
      (let ((msg (jcode-emacs--status-string conn)))
        (should (equal msg "jcode-emacs: error: boom"))
        (should-not (string-match-p "jcode: jcode:" msg))
        (should-not (string-match-p "jcode-emacs: jcode-emacs:" msg))))))

(provide 'jcode-emacs-test-m4)

;;; jcode-emacs-test-m4.el ends here
