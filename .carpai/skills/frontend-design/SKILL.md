# Frontend Design Skill
Source: anthropics/claude-code (52K+ downloads)
License: MIT

## Purpose
Generate distinctive, production-grade frontend interfaces that avoid generic "AI slop" aesthetics.

## When to Use
- User requests web components, pages, dashboards, or apps
- User asks to design/beautify any web UI
- User needs HTML/CSS layout, React components, or landing pages

## Design Principles
1. **Distinctive Identity**: Choose a specific aesthetic (brutalist, glassmorphism, minimal, retro, dark) and commit fully
2. **Typography First**: Use 2-3 curated fonts from Google Fonts or system fonts — never default sans-serif
3. **Color with Purpose**: Maximum 1 accent + 2 neutrals. No blue/purple gradients unless explicitly requested
4. **Spacing is Design**: Generous whitespace, clear visual hierarchy, responsive breakpoints
5. **Motion with Meaning**: Subtle transitions (200-300ms), hover states, skeleton loading
6. **Real Content**: Use realistic sample data, not lorem ipsum

## Anti-Patterns (禁止)
- Blue/purple gradient backgrounds
- Default system fonts without explicit selection
- CSS frameworks unless specified (Tailwind OK if requested)
- Placeholder images from placeholder.com
- Overly complex layouts for simple content

## Output Format
- Complete HTML/CSS/JS in a single file unless project is component-based
- Responsive: mobile-first, 3 breakpoints minimum
- Dark mode support preferred
- Comments explaining design decisions
