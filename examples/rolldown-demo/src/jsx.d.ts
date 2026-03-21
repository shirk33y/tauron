declare global {
  namespace JSX {
    interface IntrinsicElements {
      [elemName: string]: any;
    }
  }
}

declare module "*.svg" {
  const src: string;
  export default src;
}

declare module "*.css" {
  const _css: string;
  export default _css;
}

export {};
