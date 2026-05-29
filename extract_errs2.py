import re
with open('errors_final.txt','r',encoding='utf-8') as f:
    lines = f.readlines()

# Print lines containing "error[E" or the line after an error
in_error = False
count = 0
for i, line in enumerate(lines):
    if 'error[E' in line and '-->' not in line and 'could not compile' not in line:
        # Print this error line + next 5 lines (which contain location)
        print(f'L{i}: {line.rstrip()}')
        for j in range(1, 6):
            if i+j < len(lines):
                print(f'   {lines[i+j].rstrip()}')
        count += 1
        if count >= 80:  # Limit output
            print(f'... (truncated)')
            break
        print()
