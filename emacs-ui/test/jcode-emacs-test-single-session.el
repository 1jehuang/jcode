;;; jcode-emacs-test-single-session.el --- single-session model ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Covers the single-session contract from ADR-0008: every Emacs keeps
;; one jcode session/buffer pair, switching sessions closes the old one
;; and stops its connection, and Emacs exit stops every active bridge.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)
(require 'jcode-emacs-test-m1-helpers)

(cl-defstruct (jcode-emacs-test-single-session--entry
               (:constructor jcode-emacs-test-single-session--make-entry))
  conn
  sent)

(defun jcode-emacs-test-single-session--new-entry ()
  "Create a connecting fake connection plus captured send payloads."
  (let* ((entry (jcode-emacs-test-single-session--make-entry :sent nil))
         (conn (jcode-emacs--connection-create
                :status 'connecting
                :send-function
                (lambda (payload)
                  (push payload
                        (jcode-emacs-test-single-session--entry-sent entry))))))
    (setf (jcode-emacs-test-single-session--entry-conn entry) conn)
    entry))

(defun jcode-emacs-test-single-session--frames (entry)
  "Return parsed frames sent through ENTRY, oldest first."
  (mapcar (lambda (payload)
            (jcode-emacs-protocol-parse-line (string-trim payload)))
          (reverse (jcode-emacs-test-single-session--entry-sent entry))))

(defun jcode-emacs-test-single-session--last-request (entry name)
  "Return the most recent request frame named NAME in ENTRY."
  (car (last (cl-remove-if-not
              (lambda (frame)
                (equal (gethash "req" frame) name))
              (jcode-emacs-test-single-session--frames entry)))))

(defun jcode-emacs-test-single-session--fire-ready (conn)
  "Mark CONN ready and run queued ready callbacks."
  (setf (jcode-emacs--connection-status conn) 'ready)
  (let ((callbacks (nreverse (jcode-emacs--connection-ready-callbacks conn))))
    (setf (jcode-emacs--connection-ready-callbacks conn) nil)
    (dolist (callback callbacks)
      (funcall callback conn))))

(defun jcode-emacs-test-single-session--feed-reply (entry reply-to ev fields)
  "Feed a JSON reply frame for REPLY-TO with event EV and string FIELDS."
  (let ((frame (make-hash-table :test 'equal)))
    (puthash "v" 1 frame)
    (puthash "reply_to" reply-to frame)
    (puthash "ev" ev frame)
    (dolist (field fields)
      (puthash (car field) (cdr field) frame))
    (jcode-emacs-transport-feed
     (jcode-emacs-test-single-session--entry-conn entry)
     (concat (json-encode frame) "\n"))))

(defun jcode-emacs-test-single-session--feed-attached (entry reply-to id dir)
  "Reply with `attached' for session ID in DIR."
  (let ((info (make-hash-table :test 'equal)))
    (puthash "session_id" id info)
    (puthash "title" id info)
    (puthash "working_dir" dir info)
    (puthash "status" "idle" info)
    (puthash "saved" :false info)
    (puthash "archived" :false info)
    (jcode-emacs-test-single-session--feed-reply
     entry reply-to "attached" (list (cons "session" info)))))

(defun jcode-emacs-test-single-session--call-entry (entry dir)
  "Invoke `jcode-emacs' interactively in DIR against ENTRY."
  (let ((default-directory (file-name-as-directory dir))
        (noninteractive nil)
        (current-prefix-arg nil)
        (jcode-emacs-prompt-working-directory nil)
        (jcode-emacs-working-directory nil))
    (cl-letf (((symbol-function 'jcode-emacs--connect)
               (lambda (_buffer &optional working-dir)
                 (setf (jcode-emacs--connection-working-dir
                        (jcode-emacs-test-single-session--entry-conn entry))
                       (jcode-emacs--normalize-working-directory working-dir))
                 (setq jcode-emacs--connection
                       (jcode-emacs-test-single-session--entry-conn entry))
                 (jcode-emacs-test-single-session--entry-conn entry)))
              ((symbol-function 'called-interactively-p)
               (lambda (&optional _kind) t)))
      (jcode-emacs))))

(defun jcode-emacs-test-single-session--count-buffers (prefix)
  "Count live buffers whose name starts with PREFIX."
  (cl-count-if (lambda (buffer)
                 (string-prefix-p prefix (buffer-name buffer)))
               (buffer-list)))

(ert-deftest jcode-emacs-test-single-session-repeated-entry ()
  "Two M-x jcode-emacs calls leave exactly one session and one buffer pair."
  (let* ((entry (jcode-emacs-test-single-session--new-entry))
         (conn (jcode-emacs-test-single-session--entry-conn entry))
         (root-a (make-temp-file "jcode-ss-a-" t))
         (root-b (make-temp-file "jcode-ss-b-" t))
         (dir-a (file-name-as-directory root-a))
         (dir-b (file-name-as-directory root-b))
         (jcode-emacs--connection nil)
         (jcode-emacs-working-directory nil)
         (jcode-emacs-prompt-working-directory nil))
    (unwind-protect
        (progn
          (jcode-emacs-test-single-session--call-entry entry root-a)
          (jcode-emacs-test-single-session--fire-ready conn)
          (jcode-emacs-test-single-session--feed-reply
           entry
           (gethash "id"
                    (jcode-emacs-test-single-session--last-request
                     entry "list_sessions"))
           "sessions" (list (cons "sessions" [])))
          (let ((request (jcode-emacs-test-single-session--last-request
                          entry "create_session")))
            (should request)
            (should (equal (gethash "working_dir" request) dir-a))
            (jcode-emacs-test-single-session--feed-attached
             entry (gethash "id" request) "s-1" dir-a))
          (should (jcode-emacs-session-get "s-1"))
          ;; Second M-x from another directory replaces s-1 with s-2.
          (jcode-emacs-test-single-session--call-entry entry root-b)
          (let ((request (jcode-emacs-test-single-session--last-request
                          entry "create_session")))
            (should request)
            (should (equal (gethash "working_dir" request) dir-b))
            (jcode-emacs-test-single-session--feed-attached
             entry (gethash "id" request) "s-2" dir-b))
          (should (= (length (jcode-emacs-session-list)) 1))
          (should (jcode-emacs-session-get "s-2"))
          (should-not (jcode-emacs-session-get "s-1"))
          (should (= 1 (jcode-emacs-test-single-session--count-buffers
                        "*jcode: ")))
          (should (= 1 (jcode-emacs-test-single-session--count-buffers
                        "*jcode-emacs-input:"))))
      (jcode-emacs-session--close-others nil)
      (ignore-errors (jcode-emacs-transport-stop conn))
      (setq jcode-emacs--connection nil)
      (ignore-errors (delete-directory root-a t))
      (ignore-errors (delete-directory root-b t)))))

(ert-deftest jcode-emacs-test-single-session-switch-closes-old ()
  "Opening another session kills the old buffer and stops its connection."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "ss-old"))
         (old-session (jcode-emacs-test--ctx-session ctx))
         (old-conn (jcode-emacs-test--ctx-conn ctx))
         (old-buf (jcode-emacs--session-buffer old-session))
         (stops 0)
         (orig-stop (symbol-function 'jcode-emacs-transport-stop)))
    (unwind-protect
        (cl-letf (((symbol-function 'jcode-emacs-transport-stop)
                   (lambda (conn)
                     (when (eq conn old-conn)
                       (setq stops (1+ stops)))
                     (funcall orig-stop conn))))
          (jcode-emacs-sessions-open "ss-new")
          (should-not (jcode-emacs-session-get "ss-old"))
          (should-not (buffer-live-p old-buf))
          (should (>= stops 1))
          (should (jcode-emacs-session-get "ss-new"))
          (should (= (length (jcode-emacs-session-list)) 1)))
      (let ((new-session (jcode-emacs-session-get "ss-new")))
        (when new-session
          (jcode-emacs-session--close new-session)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-single-session-kill-emacs-stops-all ()
  "`kill-emacs-hook' stops global and session connections silently."
  (let* ((global-conn (jcode-emacs--connection-create :status 'ready))
         (session-conn (jcode-emacs--connection-create :status 'ready))
         (jcode-emacs--connection global-conn)
         (jcode-emacs--sessions (make-hash-table :test 'equal))
         (session (jcode-emacs-session-create "ss-exit"))
         (stops nil)
         (notifications nil)
         (orig-stop (symbol-function 'jcode-emacs-transport-stop)))
    (unwind-protect
        (cl-letf (((symbol-function 'jcode-emacs-transport-stop)
                   (lambda (conn)
                     (push conn stops)
                     (funcall orig-stop conn))))
          (setf (jcode-emacs--session-connection session) session-conn
                (jcode-emacs--connection-status-callback global-conn)
                (lambda (_conn) (push 'global notifications))
                (jcode-emacs--connection-status-callback session-conn)
                (lambda (_conn) (push 'session notifications)))
          (jcode-emacs--kill-emacs-cleanup)
          (should-not jcode-emacs--connection)
          (should (= (length stops) 2))
          (should (memq global-conn stops))
          (should (memq session-conn stops))
          (should-not notifications))
      (jcode-emacs-session--close session))))

(ert-deftest jcode-emacs-test-single-session-kill-transcript-stops-conn ()
  "Killing the transcript buffer stops its session connection."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "ss-kill-chat"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (stops 0)
         (orig-stop (symbol-function 'jcode-emacs-transport-stop)))
    (unwind-protect
        (cl-letf (((symbol-function 'jcode-emacs-transport-stop)
                   (lambda (c)
                     (when (eq c conn) (setq stops (1+ stops)))
                     (funcall orig-stop c))))
          (kill-buffer chat)
          (should-not (jcode-emacs-session-get "ss-kill-chat"))
          (should-not (buffer-live-p input))
          (should (>= stops 1)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-single-session-kill-input-stops-conn ()
  "Killing the input buffer closes the session and stops its connection."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "ss-kill-input"))
         (session (jcode-emacs-test--ctx-session ctx))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session))
         (stops 0)
         (orig-stop (symbol-function 'jcode-emacs-transport-stop)))
    (unwind-protect
        (cl-letf (((symbol-function 'jcode-emacs-transport-stop)
                   (lambda (c)
                     (when (eq c conn) (setq stops (1+ stops)))
                     (funcall orig-stop c))))
          (kill-buffer input)
          (should-not (jcode-emacs-session-get "ss-kill-input"))
          (should-not (buffer-live-p chat))
          (should (>= stops 1)))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-single-session)

;;; jcode-emacs-test-single-session.el ends here
