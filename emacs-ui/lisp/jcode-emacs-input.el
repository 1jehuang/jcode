;;; jcode-emacs-input.el --- independent input buffer and history ring -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Independent input area for a jcode-emacs session.  RET sends the
;; current text (inserting a queued local bubble in the transcript),
;; M-RET / C-j insert a newline, and M-p / M-n walk the send ring while
;; preserving the current draft.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)
(require 'jcode-emacs-slash)

(defvar-local jcode-emacs-input--session nil
  "Session struct bound to the current input buffer.")

(defvar-local jcode-emacs-input--draft ""
  "Draft saved while navigating the send ring.")

(defvar-local jcode-emacs-input--ring-index nil
  "Current position in the send ring, or nil when editing fresh input.")

(defvar jcode-emacs-input-mode-map
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map text-mode-map)
    (define-key map (kbd "RET") #'jcode-emacs-input-send)
    (define-key map (kbd "M-RET") #'jcode-emacs-input-newline)
    (define-key map (kbd "C-j") #'jcode-emacs-input-newline)
    (define-key map (kbd "M-p") #'jcode-emacs-input-previous)
    (define-key map (kbd "M-n") #'jcode-emacs-input-next)
    (define-key map (kbd "TAB") #'completion-at-point)
    (define-key map (kbd "C-M-i") #'completion-at-point)
    map)
  "Keymap for `jcode-emacs-input-mode'.")

(define-derived-mode jcode-emacs-input-mode text-mode "jcode-input"
  "Major mode for a jcode-emacs input buffer.

\\{jcode-emacs-input-mode-map}"
  (setq-local jcode-emacs-input--session nil)
  (setq-local jcode-emacs-input--draft "")
  (setq-local jcode-emacs-input--ring-index nil)
  (add-hook 'completion-at-point-functions
            #'jcode-emacs-slash-completion-at-point nil t)
  (setq-local mode-line-process '(:eval (jcode-emacs-input-status-line
                                         jcode-emacs-input--session)))
  (setq-local header-line-format
              '(:eval (jcode-emacs-session-header-line
                       jcode-emacs-input--session))))

(defun jcode-emacs-input-status-line (session)
  "Return the input mode-line status for SESSION.
Shows whether a turn is active and how many soft interrupts are pending."
  (if (null session)
      ""
    (let ((pending (or (jcode-emacs--session-pending-soft-interrupts session) 0)))
      (concat (if (jcode-emacs-session-turn-active-p session)
                  " [turn active]"
                " [ready]")
              (if (> pending 0)
                  (format " [pending %d]" pending)
                "")))))

(defun jcode-emacs-input-refresh-mode-line (session)
  "Request redisplay of SESSION's input buffer mode-line."
  (let ((buf (jcode-emacs--session-input-buffer session)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (force-mode-line-update)))))

(defun jcode-emacs-input-open (session)
  "Create and return the input buffer for SESSION."
  (let* ((id (jcode-emacs--session-id session))
         (name (format "*jcode-emacs-input:%s*" id))
         (buffer (get-buffer-create name)))
    (with-current-buffer buffer
      (jcode-emacs-input-mode)
      (setq-local jcode-emacs-input--session session)
      (add-hook 'kill-buffer-hook #'jcode-emacs-input--kill-buffer nil t))
    (setf (jcode-emacs--session-input-buffer session) buffer)
    buffer))

(defun jcode-emacs-input--kill-buffer ()
  "Close the bound session when its input buffer is killed."
  (let ((session jcode-emacs-input--session))
    (when session
      (setq jcode-emacs-input--session nil)
      (setf (jcode-emacs--session-input-buffer session) nil)
      (jcode-emacs-session--close session))))

(defun jcode-emacs-input--replace-buffer (text)
  "Replace the current input buffer contents with TEXT."
  (let ((inhibit-read-only t))
    (erase-buffer)
    (insert text)
    (goto-char (point-max))))

(defun jcode-emacs-input--current-text ()
  "Return the trimmed current input text."
  (string-trim (buffer-substring-no-properties (point-min) (point-max))))

(defun jcode-emacs-input--push-ring (session text)
  "Record TEXT in SESSION's send ring."
  (setf (jcode-emacs--session-input-ring session)
        (cons text (jcode-emacs--session-input-ring session))))

(defun jcode-emacs-input-newline ()
  "Insert a newline in the input buffer without sending."
  (interactive)
  (insert "\n"))

(defun jcode-emacs-input-send ()
  "Send the current input text to the session.
Clears the input buffer and records the message in the send ring only
on success; a send failure keeps the draft intact."
  (interactive)
  (let ((session jcode-emacs-input--session)
        (input-buffer (current-buffer))
        (text (jcode-emacs-input--current-text)))
    (unless session
      (user-error "jcode-emacs: input buffer is not bound to a session"))
    (when (string-empty-p text)
      (user-error "jcode-emacs: empty message"))
    (let ((slash-result (jcode-emacs-slash-execute-input session text)))
      (cond
       ((eq slash-result 'executed)
        ;; `/new' and `/quit' close this input buffer; never erase whichever
        ;; buffer happens to become current after the kill.
        (when (buffer-live-p input-buffer)
          (with-current-buffer input-buffer
            (let ((inhibit-read-only t))
              (erase-buffer))
            (setq jcode-emacs-input--ring-index nil
                  jcode-emacs-input--draft ""))
          (jcode-emacs-input--push-ring session text)))
       ((eq slash-result 'did-you-mean) nil)
       (t
        (condition-case err
            (progn
              (jcode-emacs-session-send-message session text)
              (let ((inhibit-read-only t))
                (erase-buffer))
              (setq jcode-emacs-input--ring-index nil
                    jcode-emacs-input--draft "")
              (jcode-emacs-input--push-ring session text))
          (error
           (user-error "jcode-emacs: send failed: %s"
                       (error-message-string err)))))))))

(defun jcode-emacs-input-previous ()
  "Show the previous (older) message from the send ring."
  (interactive)
  (let* ((session jcode-emacs-input--session)
         (ring (and session (jcode-emacs--session-input-ring session)))
         (index (if (null jcode-emacs-input--ring-index)
                    -1
                  jcode-emacs-input--ring-index))
         (next (1+ index)))
    (when session
      (cond
       ((null ring)
        (message "jcode-emacs: no input history"))
       ((< next (length ring))
        (when (= index -1)
          (setq jcode-emacs-input--draft (jcode-emacs-input--current-text)))
        (setq jcode-emacs-input--ring-index next)
        (jcode-emacs-input--replace-buffer (nth next ring)))
       (t
        (message "jcode-emacs: beginning of input history"))))))

(defun jcode-emacs-input-next ()
  "Show the next (newer) message from the send ring, or restore the draft."
  (interactive)
  (when (and jcode-emacs-input--session jcode-emacs-input--ring-index)
    (let ((new (1- jcode-emacs-input--ring-index)))
      (if (>= new 0)
          (progn
            (setq jcode-emacs-input--ring-index new)
            (jcode-emacs-input--replace-buffer
             (nth new (jcode-emacs--session-input-ring
                       jcode-emacs-input--session))))
        (setq jcode-emacs-input--ring-index nil)
        (jcode-emacs-input--replace-buffer jcode-emacs-input--draft)))))

(provide 'jcode-emacs-input)

;;; jcode-emacs-input.el ends here
