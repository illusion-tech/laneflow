/** 页首的语言链接。没有脚本时，它打开同一页的另一种语言。 */
import { connectLanguageLink } from './language';

const link = document.querySelector<HTMLAnchorElement>('.language');
if (link) connectLanguageLink(link);
