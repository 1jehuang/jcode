;;; jcode-emacs-test-m1-helpers.el --- helpers for M1 session/render tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Shared helpers for driving an M1 session through a fake connection
;; and replaying NDJSON fixtures into the coalescing queue.

;;; Code:

(require 'cl-lib)
(require 'jcode-emacs)

(defconst jcode-emacs-test--m1-fixtures-dir
  (expand-file-name "fixtures/m1"
                    (file-name-directory (or load-file-name buffer-file-name "")))
  "Directory holding M1 NDJSON fixtures.")

(cl-defstruct jcode-emacs-test--ctx
  session
  conn
  sent)

(defun jcode-emacs-test--new-session-ctx (id &optional no-connection)
  "Create session ID and wire it to a fake connection unless NO-CONNECTION."
  (let* ((session (jcode-emacs-session-create id))
         (ctx (make-jcode-emacs-test--ctx :session session)))
    (unless no-connection
      (let ((conn (jcode-emacs--connection-create
                   :status 'ready
                   :send-function
                   (lambda (payload)
                     (push payload (jcode-emacs-test--ctx-sent ctx)))
                   :event-handler
                   (lambda (_conn ev frame)
                     (jcode-emacs-session-route-event ev frame)))))
        (setf (jcode-emacs-test--ctx-conn ctx) conn
              (jcode-emacs--session-connection session) conn)))
    ctx))

(defun jcode-emacs-test--feed-text (ctx content)
  "Feed NDJSON TEXT line by line into CTX's connection."
  (let ((start 0)
        (conn (jcode-emacs-test--ctx-conn ctx)))
    (while (string-match "\n" content start)
      (let ((end (match-end 0)))
        (jcode-emacs-transport-feed conn (substring content start end))
        (setq start end)))
    (when (< start (length content))
      (jcode-emacs-transport-feed conn (substring content start)))))

(defun jcode-emacs-test--feed-fixture (ctx name)
  "Feed fixture NAME from fixtures/m1 into CTX's connection."
  (let ((path (expand-file-name name jcode-emacs-test--m1-fixtures-dir)))
    (jcode-emacs-test--feed-text
     ctx
     (with-temp-buffer
       (insert-file-contents path)
       (buffer-string)))))

(defun jcode-emacs-test--sent-frames-ctx (ctx)
  "Return parsed frames sent through CTX's fake connection, oldest first."
  (mapcar (lambda (payload)
            (jcode-emacs-protocol-parse-line (string-trim payload)))
          (reverse (jcode-emacs-test--ctx-sent ctx))))

(defun jcode-emacs-test--buffer-string (session)
  "Return the transcript buffer contents of SESSION."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (buffer-string)))

(defun jcode-emacs-test--event-frame (session-id ev fields)
  "Build a hash-table frame for SESSION-ID with event EV and FIELDS alist."
  (let ((frame (make-hash-table :test 'equal)))
    (puthash "v" 1 frame)
    (puthash "ev" ev frame)
    (puthash "session_id" session-id frame)
    (dolist (pair fields)
      (puthash (car pair) (cdr pair) frame))
    frame))

(defun jcode-emacs-test--count (needle haystack)
  "Count non-overlapping occurrences of NEEDLE in HAYSTACK."
  (let ((start 0)
        (count 0))
    (while (string-match (regexp-quote needle) haystack start)
      (setq count (1+ count)
            start (match-end 0)))
    count))

(defun jcode-emacs-test--cleanup (ctx)
  "Release buffers/timer/registry entries associated with CTX."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (buf (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session)))
    (when (jcode-emacs--session-flush-timer session)
      (cancel-timer (jcode-emacs--session-flush-timer session))
      (setf (jcode-emacs--session-flush-timer session) nil))
    (when (fboundp 'jcode-emacs-tools-stop-spinner)
      (jcode-emacs-tools-stop-spinner session))
    (jcode-emacs-session-unregister session)
    (dolist (buffer (list buf input))
      (when (buffer-live-p buffer)
        (kill-buffer buffer)))
    (setf (jcode-emacs--session-buffer session) nil
          (jcode-emacs--session-input-buffer session) nil)))

(provide 'jcode-emacs-test-m1-helpers)

;;; jcode-emacs-test-m1-helpers.el ends here
