// Crops the SVG files of `render/` and saves them with captions as PNG files at twice the size.
// Usage: node render.mjs <folder with the SVG files> [output folder]
import { execSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const [from, to = here] = process.argv.slice(2);
if (!from) throw new Error('usage: node render.mjs <folder with the SVG files> [output folder]');

function playwright() {
  try {
    return createRequire(import.meta.url)('playwright');
  } catch {
    const root = execSync('npm root -g').toString().trim();
    return createRequire(join(root, 'x.js'))('playwright');
  }
}

// `crop` is `x y width height` in millimetres of the drawing, y down; `labels` are texts centred
// at `x y`.
const pictures = [
  {
    file: 'board.png',
    dark: true,
    width: 880,
    panels: [
      {
        svg: 'board.svg',
        crop: '5.5 -27 36 18.5',
        labels: [
          [8, -22.2, 'Chip capacitor'],
          [8, -17.8, 'Round pad with arcs'],
          [8, -12.6, 'Rounded pad'],
          [15.6, -10.1, 'Vias join both sides'],
          [28.5, -18, 'Polygon pour'],
        ],
      },
    ],
    legend: [
      ['#ff0000', 'Top copper'],
      ['#0000ff', 'Bottom copper'],
      ['#ffff00', 'Top silkscreen'],
      ['#0d2b1a', 'Board'],
    ],
  },
  { file: 'sheet.png', width: 1000, panels: [{ svg: 'sheet.svg', crop: '74 -137 122 70' }] },
  {
    file: 'symbols.png',
    width: 1000,
    panels: [
      { svg: 'symbol-1.svg', caption: 'PinProperties', crop: '-20 -6 36 25.2' },
      { svg: 'symbol-2.svg', caption: 'Mixed with shape and text', crop: '-5 -9 30 21' },
      { svg: 'symbol-3.svg', caption: 'Resistor - Standard', crop: '-14 -8.5 30 21' },
    ],
  },
  {
    file: 'footprint.png',
    dark: true,
    width: 1000,
    panels: [
      { svg: 'footprint.svg', caption: 'As read from Simple.PcbLib' },
      { svg: 'written.svg', caption: 'Written to a new library and read back: the vias are reported as left out' },
    ],
    legend: [
      ['#ff0000', 'Top copper'],
      ['#ffff00', 'Top silkscreen'],
      ['#ff00ff', 'Mechanical 13'],
      ['#008000', 'Mechanical 15'],
    ],
  },
];

function html({ panels, legend = [], dark, width }) {
  const figures = panels.map(({ svg, caption, crop, labels = [] }) => {
    let text = readFileSync(join(from, svg), 'utf8').replace(/ width="[^"]*mm" height="[^"]*mm"/, '');
    if (crop) text = text.replace(/viewBox="[^"]*"/, `viewBox="${crop}"`);
    const notes = labels.map(
      ([x, y, label]) =>
        `<text x="${x}" y="${y}" font-size="0.7" fill="#ffffff" text-anchor="${x < 10 ? 'start' : 'middle'}">${label}</text>`,
    );
    text = text.replace('</svg>', `${notes.join('')}</svg>`);
    return `<figure>${text}${caption ? `<figcaption>${caption}</figcaption>` : ''}</figure>`;
  });
  const keys = legend.map(([color, name]) => `<span><i style="background:${color}"></i>${name}</span>`);
  return `<style>
    body { margin: 0; width: ${width}px; font: 15px/1.4 "Liberation Sans", Arial, sans-serif;
      background: ${dark ? '#001020' : '#fffcf8'}; color: ${dark ? '#e6edf3' : '#1f2328'}; }
    main { display: flex; gap: 12px; }
    figure { margin: 0; flex: 1; min-width: 0; }
    svg { display: block; width: 100%; height: auto; }
    figcaption { padding: 8px 12px 12px; text-align: center; }
    footer { display: flex; gap: 24px; justify-content: center; padding: 8px 12px 14px; }
    footer:empty { display: none; }
    i { display: inline-block; width: 14px; height: 14px; margin-right: 8px; vertical-align: -2px;
      border: 1px solid #8b949e; }
  </style><main>${figures.join('')}</main><footer>${keys.join('')}</footer>`;
}

const browser = await playwright().chromium.launch();
for (const picture of pictures) {
  const page = await browser.newPage({
    viewport: { width: picture.width, height: 100 },
    deviceScaleFactor: 2,
  });
  await page.setContent(html(picture));
  await page.screenshot({ path: join(to, picture.file), fullPage: true });
  await page.close();
}
await browser.close();
