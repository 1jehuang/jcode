;;; jcode-emacs-test-helpers.el --- shared helpers for ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Helpers for feeding NDJSON frames into the protocol layer and for
;; driving a deterministic fake `jcode api-bridge --stdio' process.

;;; Code:

(require 'cl-lib)
(require 'jcode-emacs)

(cl-defstruct jcode-emacs-test--state
  conn
  sent
  events)

(defun jcode-emacs-test--new-state ()
  "Create a fake connection plus captured sent payloads and events."
  (let* ((state (make-jcode-emacs-test--state))
         (conn (jcode-emacs--connection-create
                :transport 'stdio
                :status 'connecting
                :send-function
                (lambda (payload)
                  (push payload (jcode-emacs-test--state-sent state)))
                :event-handler
                (lambda (_conn ev frame)
                  (push (cons ev frame) (jcode-emacs-test--state-events state))))))
    (setf (jcode-emacs-test--state-conn state) conn)
    state))

(defun jcode-emacs-test--sent-frames (state)
  "Return parsed frames sent via STATE, oldest first."
  (mapcar (lambda (payload)
            (jcode-emacs-protocol-parse-line (string-trim payload)))
          (reverse (jcode-emacs-test--state-sent state))))

(defun jcode-emacs-test--events (state)
  "Return captured events for STATE, oldest first."
  (reverse (jcode-emacs-test--state-events state)))

(defun jcode-emacs-test--feed-line (state line)
  "Feed LINE plus newline into STATE's connection."
  (jcode-emacs-transport-feed (jcode-emacs-test--state-conn state)
                              (concat line "\n")))

(defun jcode-emacs-test--feed-file (state path)
  "Read NDJSON from PATH and feed it line by line into STATE."
  (let ((content (with-temp-buffer
                   (insert-file-contents path)
                   (buffer-string)))
        (start 0))
    (while (string-match "\n" content start)
      (let ((end (match-end 0)))
        (jcode-emacs-transport-feed (jcode-emacs-test--state-conn state)
                                    (substring content start end))
        (setq start end)))
    (when (< start (length content))
      (jcode-emacs-transport-feed (jcode-emacs-test--state-conn state)
                                  (substring content start)))))

(defun jcode-emacs-test--wait-until (predicate timeout)
  "Wait up to TIMEOUT seconds for PREDICATE to return non-nil."
  (let ((deadline (+ (float-time) timeout)))
    (while (and (not (funcall predicate)) (< (float-time) deadline))
      (accept-process-output nil 0.05))
    (funcall predicate)))

(defun jcode-emacs-test--write-fake-bridge ()
  "Write an executable fake `jcode api-bridge --stdio' script.
It answers the first request (hello) with `hello_ok' and writes a
marker line to stderr."
  (let ((file (make-temp-file "jcode-fake-bridge-" nil ".sh")))
    (with-temp-file file
      (insert
       "#!/bin/sh\n"
       "read -r hello || exit 0\n"
       "printf 'fake-stderr: bridge starting\\n' >&2\n"
       "id=$(printf '%s\\n' \"$hello\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n"
       "[ -n \"$id\" ] || id=1\n"
       "printf '{\"v\":1,\"reply_to\":%s,\"ev\":\"hello_ok\",\"version\":1,"
       "\"server\":\"jcode/fake-0.1\","
       "\"capabilities\":[\"sessions\",\"streaming\",\"text_framing\",\"tool_output_delta\"]}\\n' \"$id\"\n"
       "while read -r line; do :; done\n"))
    (set-file-modes file #o755)
    file))

(provide 'jcode-emacs-test-helpers)

;;; jcode-emacs-test-helpers.el ends here
