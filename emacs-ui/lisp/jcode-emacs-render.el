;;; jcode-emacs-render.el --- transcript rendering primitives -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Rendering layer for the transcript buffer: user/assistant/system/error
;; blocks, streaming text with text_replace rollback, folded reasoning
;; blocks, tool rows, usage cards, and full history rebuilds.
;;
;; All buffer mutations happen inside `jcode-emacs--with-ui' so the
;; transcript stays read-only while undo/cursor state remain clean.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-faces)
(require 'jcode-emacs-session)

(declare-function jcode-emacs-tools-insert-history-card "jcode-emacs-tools"
                  (session call-id name input content))

(defvar jcode-emacs-follow-output t
  "Whether transcript windows at the bottom follow new output.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defvar jcode-emacs-render-fold-header-keymap
  (let ((map (make-sparse-keymap)))
    (define-key map [mouse-1] #'jcode-emacs-render-mouse-toggle-fold)
    map)
  "Keymap attached to foldable header text.
`mouse-1' toggles the fold at the clicked header position.")

(defface jcode-emacs-user-face
  '((t :weight bold))
  "Face for user message blocks.")

(defface jcode-emacs-assistant-face
  '((t :inherit default))
  "Face for assistant message blocks.")

(defface jcode-emacs-system-face
  '((t :slant italic))
  "Face for system status lines.")

(defface jcode-emacs-error-face
  '((t :inherit error))
  "Face for error status lines.
Maps to TUI `error_color()'.")

(defface jcode-emacs-reasoning-face
  '((t :slant italic))
  "Face for reasoning blocks.")

(defface jcode-emacs-queued-face
  '((t :slant italic))
  "Face for a user message that is sent but not yet accepted.")

(defface jcode-emacs-tool-face
  '((t :family "monospace"))
  "Face for tool rows.")

(defvar jcode-emacs-render--block-counter 0
  "Counter for generating anonymous assistant/reasoning block keys.")

(defun jcode-emacs-render--window-at-bottom-p (window)
  "Return non-nil when WINDOW shows its buffer's end."
  (and (window-live-p window)
       (= (window-point window) (point-max))
       (or (pos-visible-in-window-p (point-max) window)
           (let ((end (window-end window t)))
             (and end (>= end (point-max)))))))

(defun jcode-emacs-render--follow-targets ()
  "Return windows that should follow output inserted in the current buffer."
  (when (and (boundp 'jcode-emacs-follow-output)
             jcode-emacs-follow-output
             (not (bound-and-true-p isearch-mode))
             (not (region-active-p)))
    (cl-remove-if-not
     (lambda (window)
       (and (not (window-parameter window 'jcode-emacs-follow-paused))
            (jcode-emacs-render--window-at-bottom-p window)))
     (get-buffer-window-list (current-buffer) nil t))))

(defun jcode-emacs-render--follow-windows (windows)
  "Point WINDOWS at the end of the current buffer after insertion."
  (when (and windows
             (boundp 'jcode-emacs-follow-output)
             jcode-emacs-follow-output
             (not (bound-and-true-p isearch-mode))
             (not (region-active-p)))
    (dolist (window windows)
      (when (and (window-live-p window)
                 (eq (window-buffer window) (current-buffer)))
        (set-window-point window (point-max))
        (unless (pos-visible-in-window-p (point-max) window)
          (with-selected-window window
            (recenter -1)))))))

(defmacro jcode-emacs--with-ui (&rest body)
  "Run BODY with transcript buffer edits silenced and read-only inhibited."
  (declare (indent 0) (debug t))
  `(let ((inhibit-read-only t))
     (let ((jcode-emacs--follow-windows
            (jcode-emacs-render--follow-targets)))
       (let ((result (with-silent-modifications
                       (save-excursion
                         ,@body))))
         (jcode-emacs-render--follow-windows jcode-emacs--follow-windows)
         result))))

(cl-defstruct (jcode-emacs--block (:constructor jcode-emacs--block-create))
  "Rendering record for one transcript block.
START/END may be markers (streaming blocks) or buffer positions (history)."
  key kind role start end text face active
  fold-overlay body-start body-end message-id queued)

;;; Small helpers

(defun jcode-emacs-render--next-key (prefix)
  "Return a fresh block key with PREFIX."
  (format "%s-%d" prefix
          (setq jcode-emacs-render--block-counter
                (1+ jcode-emacs-render--block-counter))))

(defun jcode-emacs-render-block-start (block)
  "Return BLOCK's start position as an integer."
  (let ((start (jcode-emacs--block-start block)))
    (if (markerp start) (marker-position start) start)))

(defun jcode-emacs-render-block-end (block)
  "Return BLOCK's end position as an integer."
  (let ((end (jcode-emacs--block-end block)))
    (if (markerp end) (marker-position end) end)))

(defun jcode-emacs-render-block-preview (block)
  "Return a short one-line preview of BLOCK's text."
  (let* ((text (or (jcode-emacs--block-text block) ""))
         (line (car (split-string text "\n"))))
    (if (> (length line) 60)
        (concat (substring line 0 60) "…")
      line)))

(defun jcode-emacs-render--line-count (text)
  "Return the number of display lines in TEXT.
A trailing newline does not create an extra empty line."
  (if (or (not (stringp text)) (string-empty-p text))
      0
    (let ((count (length (split-string text "\n" nil))))
      (if (string-suffix-p "\n" text) (1- count) count))))

(defun jcode-emacs-render-refresh-header (session)
  "Request redisplay of SESSION's transcript and input header lines."
  (let ((buffers (delq nil
                       (list (jcode-emacs--session-buffer session)
                             (and (fboundp 'jcode-emacs--session-input-buffer)
                                  (jcode-emacs--session-input-buffer session))))))
    (dolist (buf buffers)
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (force-mode-line-update))))))

(defun jcode-emacs-render-follow-paused-p (&optional buffer)
  "Return non-nil when a window showing BUFFER has paused auto-follow."
  (let ((buffer (or buffer (current-buffer))))
    (cl-some (lambda (window)
               (window-parameter window 'jcode-emacs-follow-paused))
             (get-buffer-window-list buffer nil t))))

(defun jcode-emacs-render-follow-post-command ()
  "Update per-window auto-follow state after a user command."
  (unless (or (bound-and-true-p isearch-mode)
              (region-active-p)
              (not (bound-and-true-p jcode-emacs-follow-output)))
    (let (changed)
      (dolist (window (get-buffer-window-list (current-buffer) nil t))
        (when (window-live-p window)
          (let ((paused (not (jcode-emacs-render--window-at-bottom-p window))))
            (unless (eq paused
                        (and (window-parameter
                              window 'jcode-emacs-follow-paused)
                             t))
              (set-window-parameter window 'jcode-emacs-follow-paused
                                    (and paused t))
              (setq changed t)))))
      (when changed
        (force-mode-line-update t)))))

(defun jcode-emacs-scroll-to-bottom (&optional window)
  "Move WINDOW (or the transcript window) to the newest output and resume follow."
  (interactive)
  (let* ((session (jcode-emacs-session-current))
         (buffer (and session (jcode-emacs--session-buffer session)))
         (window (cond
                  ((and (window-live-p window)
                        (eq (window-buffer window) buffer))
                   window)
                  ((and buffer (get-buffer-window buffer t)))
                  ((eq (window-buffer (selected-window)) buffer)
                   (selected-window))
                  (t nil))))
    (unless window
      (user-error "jcode-emacs: no transcript window to scroll"))
    (with-selected-window window
      (goto-char (point-max))
      (set-window-point window (point-max))
      (recenter -1))
    (set-window-parameter window 'jcode-emacs-follow-paused nil)
    (force-mode-line-update t)
    window))

(defun jcode-emacs-toggle-follow ()
  "Toggle automatic output following."
  (interactive)
  (setq jcode-emacs-follow-output (not jcode-emacs-follow-output))
  (unless jcode-emacs-follow-output
    (dolist (buffer (buffer-list))
      (dolist (window (get-buffer-window-list buffer nil t))
        (set-window-parameter window 'jcode-emacs-follow-paused nil))))
  (force-mode-line-update t)
  (message "jcode-emacs: auto-follow %s"
           (if jcode-emacs-follow-output "enabled" "disabled"))
  jcode-emacs-follow-output)

;;; Low-level insertion

(defun jcode-emacs-render--insert-block (session kind role rendered text face)
  "Insert RENDERED as a new block in SESSION's buffer.
TEXT is the stored message content, FACE is applied to RENDERED.  ROLE,
when non-nil, adds the block to the session's message list for imenu.
Returns the block record with markers at start and end of text."
  (let ((buf (jcode-emacs--session-buffer session)))
    (with-current-buffer buf
      (let* ((start (point-max)))
        (jcode-emacs--with-ui
          (goto-char (point-max))
          (insert rendered)
          (let ((end (point)))
            (when face
              (add-text-properties start end (list 'face face)))
            (insert "\n")
            (let ((block (jcode-emacs--block-create
                          :kind kind :role role :text text :face face
                          :start (copy-marker start nil)
                          :end (copy-marker end t)
                          :active t)))
              (when role
                (push block (jcode-emacs--session-messages session)))
              block)))))))

(defun jcode-emacs-render--block-append (session block text)
  "Append TEXT to BLOCK in SESSION's buffer."
  (when (and (stringp text) (not (string-empty-p text)))
    (let ((buf (jcode-emacs--session-buffer session))
          (end (jcode-emacs--block-end block))
          (face (jcode-emacs--block-face block)))
      (with-current-buffer buf
        (let ((pos (marker-position end)))
          (jcode-emacs--with-ui
            (goto-char pos)
            (insert text)
            (when face
              (add-text-properties pos (+ pos (length text)) (list 'face face))))
          (setf (jcode-emacs--block-text block)
                (concat (or (jcode-emacs--block-text block) "") text)))))))

(defun jcode-emacs-render--set-block-face (session block face)
  "Replace the face of BLOCK's text region with FACE."
  (let ((buf (jcode-emacs--session-buffer session))
        (start (jcode-emacs--block-start block))
        (end (jcode-emacs--block-end block)))
    (when (and (buffer-live-p buf) (markerp start) (markerp end))
      (with-current-buffer buf
        (let ((s (marker-position start))
              (e (marker-position end)))
          (jcode-emacs--with-ui
            (remove-text-properties s e '(face nil))
            (when face
              (add-text-properties s e (list 'face face))))
          (setf (jcode-emacs--block-face block) face))))))

(defun jcode-emacs-render-retract-block (session key block)
  "Delete BLOCK (and its trailing newline) from SESSION's buffer."
  (let ((buf (jcode-emacs--session-buffer session))
        (start (jcode-emacs--block-start block))
        (end (jcode-emacs--block-end block)))
    (when (and (buffer-live-p buf)
               (markerp start) (marker-position start)
               (markerp end) (marker-position end))
      (with-current-buffer buf
        (let ((s (marker-position start))
              (e (marker-position end)))
          (jcode-emacs--with-ui
            (when (and (< e (point-max)) (eq (char-after e) ?\n))
              (setq e (1+ e)))
            (delete-region s e)))))
    (when (jcode-emacs--block-fold-overlay block)
      (delete-overlay (jcode-emacs--block-fold-overlay block)))
    (when (and key (jcode-emacs--session-blocks session))
      (remhash key (jcode-emacs--session-blocks session)))
    (setf (jcode-emacs--session-messages session)
          (delq block (jcode-emacs--session-messages session)))
    (when (and key (equal key (jcode-emacs--session-stream-key session)))
      (setf (jcode-emacs--session-stream-key session) nil))
    (when (and key (equal key (jcode-emacs--session-last-assistant-key session)))
      (setf (jcode-emacs--session-last-assistant-key session) nil))
    (when (and key (equal key (jcode-emacs--session-reasoning-key session)))
      (setf (jcode-emacs--session-reasoning-key session) nil))))

(defun jcode-emacs-render--replace-block-text (session block text)
  "Replace BLOCK's text region with TEXT in SESSION's buffer."
  (let ((buf (jcode-emacs--session-buffer session))
        (start (jcode-emacs--block-start block))
        (end (jcode-emacs--block-end block))
        (face (jcode-emacs--block-face block)))
    (with-current-buffer buf
      (let ((s (marker-position start))
            (e (marker-position end)))
        (jcode-emacs--with-ui
          (delete-region s e)
          (goto-char (marker-position end))
          (insert text)
          (when face
            (add-text-properties s (+ s (length text)) (list 'face face))))
        (setf (jcode-emacs--block-text block) text)))))

;;; User messages and acknowledgements

(defun jcode-emacs-render--apply-user-prefix-face (session block)
  "Apply `jcode-emacs-user-prefix-face' to BLOCK's `› ' prefix on SESSION."
  (let ((buf (jcode-emacs--session-buffer session))
        (start (and block (jcode-emacs--block-start block))))
    (when (and (buffer-live-p buf) (markerp start)
               (eq (and block (jcode-emacs--block-face block))
                   'jcode-emacs-user-face))
      (with-current-buffer buf
        (let ((s (marker-position start)))
          (when (and s (>= (- (point-max) s) 2))
            (jcode-emacs--with-ui
              (add-text-properties s (+ s 2)
                                   '(face jcode-emacs-user-prefix-face))))))))
  block)

(defun jcode-emacs-render-user-message (session content &optional queued)
  "Insert a user message CONTENT into SESSION's transcript.
When QUEUED is non-nil the block uses `jcode-emacs-queued-face' and is
tracked for FIFO settlement by `message_accepted'."
  (let* ((face (if queued 'jcode-emacs-queued-face 'jcode-emacs-user-face))
         (rendered (concat "› " content))
         (block (jcode-emacs-render--insert-block
                 session 'user 'user rendered content face)))
    (setf (jcode-emacs--block-queued block) (and queued t))
    (when queued
      (setf (jcode-emacs--session-pending-user-bubbles session)
            (append (jcode-emacs--session-pending-user-bubbles session)
                    (list block))))
    (jcode-emacs-render--apply-user-prefix-face session block)
    block))

(defun jcode-emacs-render-peer-user-message (session content)
  "Insert a peer client user message CONTENT into SESSION's transcript."
  (let ((block (jcode-emacs-render--insert-block
                session 'user 'user
                (concat "› [其他客户端输入] " content)
                content 'jcode-emacs-user-face)))
    (jcode-emacs-render--apply-user-prefix-face session block)
    block))

(defun jcode-emacs-render-soft-interrupt-preview (session content)
  "Insert a queued preview bubble for a pending soft interrupt CONTENT.
The bubble is NOT added to the message_accepted FIFO; it is settled by
matching `client_id' on `soft_interrupt_injected' or retracted on
`soft_interrupts_cancelled'."
  (let ((block (jcode-emacs-render--insert-block
                session 'user 'user (concat "› " content) content
                'jcode-emacs-queued-face)))
    (setf (jcode-emacs--block-queued block) t)
    (jcode-emacs-render--apply-user-prefix-face session block)
    block))

(defun jcode-emacs-render-message-accepted (session)
  "Settle the oldest queued user bubble on SESSION as accepted."
  (let* ((pending (jcode-emacs--session-pending-user-bubbles session))
         (block (car pending)))
    (when block
      (setf (jcode-emacs--session-pending-user-bubbles session) (cdr pending))
      (jcode-emacs-render--set-block-face session block 'jcode-emacs-user-face)
      (setf (jcode-emacs--block-queued block) nil)
      block)))

;;; Assistant streaming text

(defun jcode-emacs-render-text-delta (session text &optional message-id)
  "Append TEXT to the active assistant block for MESSAGE-ID on SESSION."
  (when (and (stringp text) (not (string-empty-p text)))
    (let* ((blocks (jcode-emacs--session-blocks session))
           (key (if message-id
                    (concat "assistant:" message-id)
                  (or (jcode-emacs--session-stream-key session)
                      (jcode-emacs-render--next-key "assistant:anon"))))
           (block (gethash key blocks)))
      (cond
       ((and block (jcode-emacs--block-active block))
        (jcode-emacs-render--block-append session block text))
       (t
        (let ((new (jcode-emacs-render--insert-block
                    session 'assistant 'assistant text text
                    'jcode-emacs-assistant-face)))
          (setf (jcode-emacs--block-key new) key
                (jcode-emacs--block-message-id new) message-id)
          (puthash key new blocks)
          (jcode-emacs-session-turn-add-key session key)
          (setf (jcode-emacs--session-stream-key session) key
                (jcode-emacs--session-last-assistant-key session) key)
          new))))))

(defun jcode-emacs-render-text-done (session &optional message-id)
  "Mark the assistant block for MESSAGE-ID (or active stream) done."
  (let* ((key (if message-id
                  (concat "assistant:" message-id)
                (jcode-emacs--session-stream-key session))))
    (when key
      (let ((block (and (jcode-emacs--session-blocks session)
                        (gethash key (jcode-emacs--session-blocks session)))))
        (when block
          (setf (jcode-emacs--block-active block) nil)))
      (when (equal key (jcode-emacs--session-stream-key session))
        (setf (jcode-emacs--session-stream-key session) nil)))))

(defun jcode-emacs-render-text-replace (session text &optional message-id)
  "Replace rendered assistant text for MESSAGE-ID (or last message) on SESSION.
An empty TEXT retracts the message; replacement works after `text_done'."
  (let* ((clear (or (not (stringp text)) (string-empty-p text)))
         (key (if message-id
                  (concat "assistant:" message-id)
                (or (jcode-emacs--session-last-assistant-key session)
                    (jcode-emacs--session-stream-key session))))
         (blocks (jcode-emacs--session-blocks session))
         (block (and key (gethash key blocks))))
    (cond
     ((not block)
      (when (and (not clear) key)
        (let ((new (jcode-emacs-render--insert-block
                    session 'assistant 'assistant text text
                    'jcode-emacs-assistant-face)))
          (setf (jcode-emacs--block-key new) key
                (jcode-emacs--block-message-id new) message-id)
          (puthash key new blocks)
          (jcode-emacs-session-turn-add-key session key)
          (setf (jcode-emacs--session-last-assistant-key session) key)
          new)))
     (clear
      (jcode-emacs-render-retract-block session key block))
     (t
      (jcode-emacs-render--replace-block-text session block text)))))

;;; Reasoning blocks

(defun jcode-emacs-render--reasoning-header-text (block)
  "Return BLOCK's visible fold header text."
  (let ((overlay (jcode-emacs--block-fold-overlay block)))
    (if (and overlay (overlay-get overlay 'invisible))
        (format "▸ 思考过程 · %d 行"
                (jcode-emacs-render--line-count
                 (jcode-emacs--block-text block)))
      "▾ 思考过程")))

(defun jcode-emacs-render--refresh-reasoning-header (block)
  "Rewrite BLOCK's header to match its current fold state."
  (when (and block (eq (jcode-emacs--block-kind block) 'reasoning))
    (let ((start (jcode-emacs--block-start block))
          (body-start (jcode-emacs--block-body-start block))
          (body-end (jcode-emacs--block-body-end block))
          (end (jcode-emacs--block-end block))
          (overlay (jcode-emacs--block-fold-overlay block)))
      (when (and (markerp start) (marker-position start)
                 (markerp body-start) (marker-position body-start))
        (with-current-buffer (marker-buffer start)
          (let ((s (marker-position start))
                (bs (marker-position body-start))
                (header (jcode-emacs-render--reasoning-header-text block)))
            (jcode-emacs--with-ui
              (goto-char s)
              (delete-region s bs)
              (insert header "\n")
              (add-text-properties s (point)
                                   (list 'face 'jcode-emacs-reasoning-face
                                         'jcode-emacs-reasoning-block block
                                         'keymap jcode-emacs-render-fold-header-keymap))
              (set-marker start s)
              (let ((body-start-pos (point))
                    (body-end-pos (+ (point)
                                     (length (or (jcode-emacs--block-text block)
                                                 "")))))
                (set-marker body-start body-start-pos)
                (set-marker body-end body-end-pos)
                (when (markerp end)
                  (set-marker end body-end-pos)))
              (when overlay
                (move-overlay overlay (marker-position body-start)
                              (marker-position body-end))))))))))

(defun jcode-emacs-render-reasoning-delta (session text)
  "Append reasoning TEXT to SESSION's active folded reasoning block."
  (when (and (stringp text) (not (string-empty-p text)))
    (let* ((key (jcode-emacs--session-reasoning-key session))
           (blocks (jcode-emacs--session-blocks session))
           (block (and key (gethash key blocks))))
      (if (and block (jcode-emacs--block-active block))
          (jcode-emacs-render--append-reasoning session block text)
        (jcode-emacs-render--start-reasoning session text)))))

(defun jcode-emacs-render--start-reasoning (session text)
  "Create a new folded reasoning block containing TEXT on SESSION."
  (let ((buf (jcode-emacs--session-buffer session))
        (key (jcode-emacs-render--next-key "reasoning"))
        (blocks (jcode-emacs--session-blocks session)))
    (with-current-buffer buf
      (let* ((start (point-max))
             (header "[Reasoning]"))
        (jcode-emacs--with-ui
          (goto-char (point-max))
          (insert header)
          (let ((header-end (point)))
            (add-text-properties start header-end '(face jcode-emacs-reasoning-face))
            (insert "\n")
            (let ((body-start (point)))
              (insert text)
              (add-text-properties body-start (point) '(face jcode-emacs-reasoning-face))
              (let* ((body-end (point))
                     (body-start-marker (copy-marker body-start nil))
                     (body-end-marker (copy-marker body-end t))
                     (end-marker (copy-marker body-end t))
                     (overlay (make-overlay body-start body-end)))
                (overlay-put overlay 'invisible t)
                (overlay-put overlay 'jcode-emacs-fold t)
                (insert "\n")
                (let ((block (jcode-emacs--block-create
                              :key key :kind 'reasoning :text text
                              :face 'jcode-emacs-reasoning-face
                              :start (copy-marker start nil)
                              :end end-marker
                              :body-start body-start-marker
                              :body-end body-end-marker
                              :fold-overlay overlay
                              :active t)))
                  (puthash key block blocks)
                  (jcode-emacs-session-turn-add-key session key)
                  (setf (jcode-emacs--session-reasoning-key session) key)
                  (overlay-put overlay 'jcode-emacs-reasoning-block block)
                  (jcode-emacs-render--refresh-reasoning-header block)
                  block)))))))))

(defun jcode-emacs-render--append-reasoning (session block text)
  "Append TEXT to reasoning BLOCK in SESSION's buffer."
  (let ((buf (jcode-emacs--session-buffer session))
        (body-end (jcode-emacs--block-body-end block))
        (body-start (jcode-emacs--block-body-start block))
        (overlay (jcode-emacs--block-fold-overlay block)))
    (with-current-buffer buf
      (let ((pos (marker-position body-end)))
        (jcode-emacs--with-ui
          (goto-char pos)
          (insert text)
          (add-text-properties pos (+ pos (length text))
                               '(face jcode-emacs-reasoning-face)))
        (when overlay
          (move-overlay overlay (marker-position body-start)
                        (marker-position body-end)))
        (setf (jcode-emacs--block-text block)
              (concat (or (jcode-emacs--block-text block) "") text))
        (jcode-emacs-render--refresh-reasoning-header block)))))

(defun jcode-emacs-render-reasoning-done (session &optional _duration-secs)
  "Mark SESSION's active reasoning block complete."
  (let* ((key (jcode-emacs--session-reasoning-key session))
         (block (and key (jcode-emacs--session-blocks session)
                     (gethash key (jcode-emacs--session-blocks session)))))
    (when block
      (setf (jcode-emacs--block-active block) nil)
      (jcode-emacs-render--refresh-reasoning-header block))
    (setf (jcode-emacs--session-reasoning-key session) nil)))

(defun jcode-emacs-render-fold-overlay-at-point ()
  "Return the fold overlay at or near point, or nil."
  (let* ((line-beg (line-beginning-position))
         (line-end (line-end-position))
         (region-end (min (point-max) (+ line-end 2))))
    (or (cl-find-if (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                    (overlays-in line-beg region-end))
        (cl-find-if (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                    (overlays-in (max (point-min) (1- line-beg)) region-end)))))

(defun jcode-emacs-render-toggle-fold-at-point ()
  "Toggle the fold overlay at point.  Returns the new invisible state."
  (interactive)
  (let ((card (get-text-property (point) 'jcode-emacs-tool-card))
        (block (get-text-property (point) 'jcode-emacs-reasoning-block)))
    (cond
     ((and card (fboundp 'jcode-emacs-tools--toggle-card))
      (jcode-emacs-tools--toggle-card card (jcode-emacs-session-current)))
     (block
      (jcode-emacs-render--toggle-block-fold block))
     (t
      (let ((overlay (jcode-emacs-render-fold-overlay-at-point)))
        (if (not overlay)
            (progn
              (message "此处没有可折叠内容；在折叠行上按 TAB")
              nil)
          (let ((new (not (overlay-get overlay 'invisible)))
                (block (overlay-get overlay 'jcode-emacs-reasoning-block)))
            (overlay-put overlay 'invisible new)
            (when block
              (jcode-emacs-render--refresh-reasoning-header block))
            (message "%s" (if new "Folded" "Expanded"))
            new)))))))

(defun jcode-emacs-render-mouse-toggle-fold (&optional event)
  "Toggle the fold at the header clicked by EVENT.
Without EVENT, toggle the fold at point."
  (interactive "e")
  (if (not event)
      (jcode-emacs-render-toggle-fold-at-point)
    (let* ((posn (event-start event))
           (window (posn-window posn))
           (position (posn-point posn)))
      (when (and (windowp window)
                 (or (integerp position) (markerp position)))
        (with-current-buffer (window-buffer window)
          (save-excursion
            (goto-char position)
            (jcode-emacs-render-toggle-fold-at-point)))))))

(defun jcode-emacs-render--toggle-block-fold (block)
  "Toggle reasoning BLOCK's fold overlay and refresh its header."
  (let ((overlay (jcode-emacs--block-fold-overlay block)))
    (if (not overlay)
        (progn
          (message "此处没有可折叠内容；在折叠行上按 TAB")
          nil)
      (let ((new (not (overlay-get overlay 'invisible))))
        (overlay-put overlay 'invisible new)
        (jcode-emacs-render--refresh-reasoning-header block)
        (message "%s" (if new "Folded" "Expanded"))
        new))))

(defun jcode-emacs-render-set-all-folds (session invisible)
  "Set every fold overlay in SESSION to INVISIBLE.
Returns the number of overlays touched.  Tool cards remember the
explicit user state so later streaming updates do not undo it."
  (let ((buf (jcode-emacs--session-buffer session))
        (count 0))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (dolist (overlay (overlays-in (point-min) (point-max)))
          (when (overlay-get overlay 'jcode-emacs-fold)
            (setq count (1+ count))
            (overlay-put overlay 'invisible invisible)
            (let ((block (overlay-get overlay 'jcode-emacs-reasoning-block))
                  (card (overlay-get overlay 'jcode-emacs-tool-card)))
              (when block
                (jcode-emacs-render--refresh-reasoning-header block))
              (when (and card
                         (fboundp 'jcode-emacs-tools--set-user-expanded))
                (jcode-emacs-tools--set-user-expanded card (not invisible)))
              (when (and card
                         (fboundp 'jcode-emacs-tools--update-header))
                (jcode-emacs-tools--update-header session card)))))))
    count))

;;; Status lines, tools, usage, history

(defun jcode-emacs-render-insert-status (session text &optional kind)
  "Insert a system or error status line TEXT into SESSION's transcript.
KIND may be `error', `warning', `success', or nil (system)."
  (let* ((face (pcase kind
                 ('error 'jcode-emacs-error-face)
                 ('warning 'jcode-emacs-warning-face)
                 ('success 'jcode-emacs-success-face)
                 (_ 'jcode-emacs-system-face)))
         (prefix (pcase kind
                   ('error "[error] ")
                   ('warning "[warning] ")
                   ('success "[success] ")
                   (_ "[system] ")))
         (rendered (concat prefix text))
         (buf (jcode-emacs--session-buffer session)))
    (with-current-buffer buf
      (jcode-emacs--with-ui
        (goto-char (point-max))
        (let ((start (point)))
          (insert rendered)
          (add-text-properties start (point) (list 'face face)))
        (insert "\n")))))

(defun jcode-emacs-render--format-usage (stats)
  "Format a `response_stats' snapshot STATS as a compact usage line."
  (when (hash-table-p stats)
    (let (parts)
      (dolist (pair '(("input_tokens" . "input")
                      ("output_tokens" . "output")
                      ("prompt_tokens" . "prompt")
                      ("cache_read_tokens" . "cache_read")
                      ("cache_creation_tokens" . "cache_creation")))
        (let ((value (gethash (car pair) stats)))
          (when (numberp value)
            (push (format "%s=%s" (cdr pair) value) parts))))
      (let ((duration (gethash "duration_secs" stats)))
        (when (numberp duration)
          (push (format "duration=%.2fs" duration) parts)))
      (when parts
        (concat "[usage] " (mapconcat #'identity (nreverse parts) " "))))))

(defun jcode-emacs-render-history (session messages)
  "Rebuild SESSION's transcript from history MESSAGES.
The transcript is cleared first, so repeated history frames are
idempotent.  Tool rows are rebuilt as the same folded tool cards used
at runtime (keyed by `tool.id', or `history-<index>' when absent);
`response_stats' snapshots are rendered as before."
  (let ((buf (jcode-emacs--session-buffer session))
        (windows nil)
        (window-starts nil))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (setq windows
              (cl-remove-if-not (lambda (w) (eq (window-buffer w) buf))
                                (get-buffer-window-list buf nil t)))
        (setq window-starts
              (mapcar (lambda (w) (cons w (window-start w))) windows))
        (jcode-emacs--with-ui
          (remove-overlays)
          (erase-buffer))))
    (when (fboundp 'jcode-emacs-tools-stop-spinner)
      (jcode-emacs-tools-stop-spinner session))
    (clrhash (jcode-emacs--session-blocks session))
    (when (fboundp 'jcode-emacs--session-tools)
      (clrhash (jcode-emacs--session-tools session)))
    (when (fboundp 'jcode-emacs--session-tool-last-call-id)
      (setf (jcode-emacs--session-tool-last-call-id session) nil))
    (setf (jcode-emacs--session-messages session) nil
          (jcode-emacs--session-pending-user-bubbles session) nil
          (jcode-emacs--session-stream-key session) nil
          (jcode-emacs--session-last-assistant-key session) nil
          (jcode-emacs--session-reasoning-key session) nil
          (jcode-emacs--session-turn session) (list :active nil :stopped nil :keys nil))
    (let ((chunks nil)
          (pos 1)
          (mblocks nil)
          (message-index 0))
      (cl-labels
          ((flush-chunks ()
             (when chunks
               (let ((text (mapconcat #'identity (nreverse chunks) "")))
                 (setq chunks nil)
                 (when (buffer-live-p buf)
                   (with-current-buffer buf
                     (jcode-emacs--with-ui
                       (goto-char (point-max))
                       (insert text)))))))
           (history-call-id (tool index)
             (let ((id (and (hash-table-p tool) (gethash "id" tool))))
               (if (and id
                        (not (and (stringp id)
                                  (string-empty-p (string-trim id)))))
                   (format "%s" id)
                 (format "history-%d" index)))))
        (dolist (msg messages)
          (let* ((role (or (gethash "role" msg) "system"))
                 (content (or (gethash "content" msg) ""))
                 (tool (gethash "tool" msg))
                 (stats (gethash "response_stats" msg)))
            (pcase role
            ("user"
             (let ((rendered (concat "› " content)))
               (push (propertize rendered 'face 'jcode-emacs-user-face) chunks)
               (push (jcode-emacs--block-create
                      :kind 'user :role 'user :text content
                      :face 'jcode-emacs-user-face
                      :start pos :end (+ pos (length rendered))
                      :active nil)
                     mblocks)
               (push "\n" chunks)
               (setq pos (+ pos (length rendered) 1))))
            ("assistant"
             (let ((rendered content))
               (push (propertize rendered 'face 'jcode-emacs-assistant-face) chunks)
               (push (jcode-emacs--block-create
                      :kind 'assistant :role 'assistant :text content
                      :face 'jcode-emacs-assistant-face
                      :start pos :end (+ pos (length rendered))
                      :active nil)
                     mblocks)
               (push "\n" chunks)
               (setq pos (+ pos (length rendered) 1))))
            ("tool"
             (flush-chunks)
             (require 'jcode-emacs-tools)
             (when (buffer-live-p buf)
               (with-current-buffer buf
                 (jcode-emacs-tools-insert-history-card
                  session
                  (history-call-id tool message-index)
                  (or (and (hash-table-p tool) (gethash "name" tool)) "tool")
                  (and (hash-table-p tool) (gethash "input" tool))
                  content))
               (setq pos (with-current-buffer buf (point-max)))))
            ((or "system" "error")
             (let* ((is-error (equal role "error"))
                    (face (if is-error 'jcode-emacs-error-face
                            'jcode-emacs-system-face))
                    (rendered (concat (if is-error "[error] " "[system] ")
                                      content)))
               (push (propertize rendered 'face face) chunks)
               (push "\n" chunks)
               (setq pos (+ pos (length rendered) 1))))
            (_
             (let ((rendered (concat "[system] " content)))
               (push (propertize rendered 'face 'jcode-emacs-system-face) chunks)
               (push "\n" chunks)
               (setq pos (+ pos (length rendered) 1)))))
            (when stats
              (let ((usage (jcode-emacs-render--format-usage stats)))
                (when usage
                  (push (propertize usage 'face 'jcode-emacs-system-face) chunks)
                  (push "\n" chunks)
                  (setq pos (+ pos (length usage) 1)))))
            (setq message-index (1+ message-index))))
        (flush-chunks))
      (setf (jcode-emacs--session-messages session) mblocks)
      (when (buffer-live-p buf)
        (dolist (pair window-starts)
          (let ((window (car pair))
                (start (cdr pair)))
            (when (and (window-live-p window)
                       (eq (window-buffer window) buf))
              (set-window-start
               window
               (min (max 1 start)
                    (with-current-buffer buf (point-max)))
               t))))))))

(defun jcode-emacs-render-discard-turn-assistant (session)
  "Remove assistant and reasoning blocks created during SESSION's turn."
  (let* ((turn (jcode-emacs--session-turn session))
         (keys (plist-get turn :keys))
         (blocks (jcode-emacs--session-blocks session)))
    (dolist (key keys)
      (let ((block (and blocks (gethash key blocks))))
        (when block
          (jcode-emacs-render-retract-block session key block))))
    (setf (jcode-emacs--session-turn session)
          (plist-put (copy-sequence (or turn (list))) :keys nil))
    (setf (jcode-emacs--session-stream-key session) nil
          (jcode-emacs--session-last-assistant-key session) nil
          (jcode-emacs--session-reasoning-key session) nil)))

(defun jcode-emacs-render-clear-transcript (session &optional keep-turn)
  "Erase SESSION's transcript and reset its render state.
When KEEP-TURN is non-nil the active turn state is preserved (view-only
clearing, used by `jcode-emacs-clear-view')."
  (let ((buf (jcode-emacs--session-buffer session)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (jcode-emacs--with-ui
          (erase-buffer)))))
  (clrhash (jcode-emacs--session-blocks session))
  (setf (jcode-emacs--session-messages session) nil
        (jcode-emacs--session-pending-user-bubbles session) nil
        (jcode-emacs--session-stream-key session) nil
        (jcode-emacs--session-last-assistant-key session) nil
        (jcode-emacs--session-reasoning-key session) nil)
  (unless keep-turn
    (setf (jcode-emacs--session-turn session)
          (list :active nil :stopped nil :keys nil)))
  ;; M2 tool state, when that module is present.
  (when (fboundp 'jcode-emacs--session-tools)
    (clrhash (jcode-emacs--session-tools session)))
  (when (fboundp 'jcode-emacs--session-tool-last-call-id)
    (setf (jcode-emacs--session-tool-last-call-id session) nil))
  (jcode-emacs-render-refresh-header session))

(provide 'jcode-emacs-render)

;;; jcode-emacs-render.el ends here
