const paths = {
  folder: "M2 6a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2z M2 10h20",
  zip: "M5 2h10l4 4v16H5z M10 2v2h2v2h-2v2h2v2h-2v2 M9 13h4v4H9z",
  export: "M12 15V3m-5 5 5-5 5 5M4 15v5h16v-5",
  lock: "M5 10h14v11H5z M8 10V7a4 4 0 0 1 8 0v3 M12 14v3",
  unlock: "M5 10h14v11H5z M8 10V7a4 4 0 0 1 8 0 M12 14v3",
  clock: "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0 M12 7v5l4 2",
  edit: "M4 16 16 4l4 4L8 20l-5 1z M14 6l4 4",
  save: "M4 3h13l4 4v14H3V3z M8 3v6h8V3 M7 21v-8h10v8",
  plus: "M5 12h14 M12 5v14",
  more: "M5 12h.2 M12 12h.2 M19 12h.2",
};

export function icon(name: keyof typeof paths): string {
  return `<svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${name === "more" ? 3.5 : 1.7}" stroke-linecap="round" stroke-linejoin="round"><path d="${paths[name]}"/></svg>`;
}
